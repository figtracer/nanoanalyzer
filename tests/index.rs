use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use nanoanalyzer::{
    outline::{self, Kind, Outline},
    query::{self, Change, FileStatus, ItemDiff},
    source::GitSource,
    store::Store,
    symtree::{Index, Stats},
};
use tempfile::TempDir;

/// A throwaway git repository.
struct Repo {
    dir: TempDir,
}

impl Repo {
    fn new() -> Repo {
        let repo = Repo {
            dir: TempDir::new().unwrap(),
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.path())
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

    fn write(&self, path: &str, text: &str) {
        let p = self.path().join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn remove(&self, path: &str) {
        fs::remove_file(self.path().join(path)).unwrap();
    }

    /// Commits everything and returns the root tree id.
    fn commit(&self) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "c"]);
        self.git(&["rev-parse", "HEAD^{tree}"])
    }

    fn index(&self, store: &Path) -> Index<GitSource> {
        Index::new(GitSource::open(self.path()).unwrap(), Store::open(store))
    }
}

const SAMPLE: &str = r#"//! Crate docs.

use std::fmt::{self, Display};
use crate::util::helper as h;

/// A point.
///
/// More text.
#[derive(Debug, Clone)]
pub struct Point<T> {
    pub x: T,
}

pub mod geo {
    pub mod shapes {
        /// Shape trait.
        pub trait Shape {
            const SIDES: u32;
            type Unit;
            fn area(&self) -> f64;
        }

        pub enum Kind { Circle, Square }
    }

    mod hidden;
}

impl<T> Point<T> {
    /// Makes a point.
    pub fn new(x: T) -> Self {
        Self { x }
    }
}

impl<T: Display> fmt::Display for Point<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.x)
    }
}

pub const LIMIT: usize = 10;
static mut COUNTER: u32 = 0;
type Alias = Point<u8>;
union Bits { a: u32, b: f32 }

macro_rules! square {
    ($x:expr) => { $x * $x };
}

pub fn free<'a>(
    a: &'a str,
    b: usize,
) -> &'a str
where
    'a: 'static,
{
    &a[..b] // r#raw_ident_in_comment
}
"#;

#[test]
fn outline_of_sample_file() {
    let o = outline::parse(SAMPLE.as_bytes()).unwrap();
    let got: Vec<(Kind, String, u32, &str, &str)> = o
        .items
        .iter()
        .map(|it| {
            (
                it.kind,
                it.qualified_name(),
                it.line,
                it.signature.as_str(),
                it.doc.as_str(),
            )
        })
        .collect();
    let want: Vec<(Kind, &str, u32, &str, &str)> = vec![
        (
            Kind::Use,
            "std::fmt::{self, Display}",
            3,
            "use std::fmt::{self, Display}",
            "",
        ),
        (
            Kind::Use,
            "crate::util::helper as h",
            4,
            "use crate::util::helper as h",
            "",
        ),
        (Kind::Struct, "Point", 10, "pub struct Point<T>", "A point."),
        (Kind::Mod, "geo", 14, "pub mod geo", ""),
        (Kind::Mod, "geo::shapes", 15, "pub mod shapes", ""),
        (
            Kind::Trait,
            "geo::shapes::Shape",
            17,
            "pub trait Shape",
            "Shape trait.",
        ),
        (
            Kind::Const,
            "geo::shapes::Shape::SIDES",
            18,
            "const SIDES: u32",
            "",
        ),
        (Kind::Type, "geo::shapes::Shape::Unit", 19, "type Unit", ""),
        (
            Kind::Fn,
            "geo::shapes::Shape::area",
            20,
            "fn area(&self) -> f64",
            "",
        ),
        (Kind::Enum, "geo::shapes::Kind", 23, "pub enum Kind", ""),
        (Kind::Mod, "geo::hidden", 26, "mod hidden", ""),
        (Kind::Impl, "impl Point<T>", 29, "impl<T> Point<T>", ""),
        (
            Kind::Fn,
            "Point<T>::new",
            31,
            "pub fn new(x: T) -> Self",
            "Makes a point.",
        ),
        (
            Kind::Impl,
            "impl fmt::Display for Point<T>",
            36,
            "impl<T: Display> fmt::Display for Point<T>",
            "",
        ),
        (
            Kind::Fn,
            "<Point<T> as fmt::Display>::fmt",
            37,
            "fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result",
            "",
        ),
        (Kind::Const, "LIMIT", 42, "pub const LIMIT: usize", ""),
        (Kind::Static, "COUNTER", 43, "static mut COUNTER: u32", ""),
        (Kind::Type, "Alias", 44, "type Alias = Point<u8>", ""),
        (Kind::Union, "Bits", 45, "union Bits", ""),
        (Kind::MacroRules, "square", 47, "macro_rules! square", ""),
        (
            Kind::Fn,
            "free",
            51,
            "pub fn free<'a>(a: &'a str, b: usize) -> &'a str where 'a: 'static",
            "",
        ),
    ];
    let want: Vec<(Kind, String, u32, &str, &str)> = want
        .into_iter()
        .map(|(k, n, l, s, d)| (k, n.to_string(), l, s, d))
        .collect();
    assert_eq!(got, want);

    // The span covers doc comments and attributes.
    let point = &o.items[2];
    assert_eq!(
        &SAMPLE[point.start as usize..point.end as usize][..12],
        "/// A point."
    );
    assert!(SAMPLE[point.start as usize..point.end as usize].ends_with('}'));

    let mods: Vec<(String, String, bool)> = o
        .mods
        .iter()
        .map(|m| (m.container.join("::"), m.name.clone(), m.inline))
        .collect();
    assert_eq!(
        mods,
        [
            ("".into(), "geo".into(), true),
            ("geo".into(), "shapes".into(), true),
            ("geo".into(), "hidden".into(), false)
        ]
    );

    let uses: Vec<(&str, Option<&str>, bool)> = o
        .uses
        .iter()
        .map(|u| (u.path.as_str(), u.alias.as_deref(), u.glob))
        .collect();
    assert_eq!(
        uses,
        [
            ("std::fmt", None, false),
            ("std::fmt::Display", None, false),
            ("crate::util::helper", Some("h"), false)
        ]
    );

    assert!(
        o.idents.windows(2).all(|w| w[0] < w[1]),
        "sorted and deduplicated"
    );
    for ident in ["Point", "Formatter", "area", "x", "fmt", "h", "square"] {
        assert!(o.mentions(ident), "{ident}");
    }
    assert!(
        !o.mentions("raw_ident_in_comment"),
        "comments are not identifiers"
    );
    assert!(!o.mentions("fn"), "keywords are not identifiers");

    assert_eq!(Outline::decode(&o.encode()).unwrap(), o);
    assert_eq!(
        outline::parse(SAMPLE.as_bytes()).unwrap().encode(),
        o.encode(),
        "pure function of the bytes"
    );
}

#[test]
fn signature_ignores_layout() {
    let one = outline::parse(b"fn f<T>(a: u32, b: T) -> u32 where T: Clone { a }").unwrap();
    let multi = outline::parse(
        b"fn f<T>(\n    a: u32,\n    b: T,\n) -> u32\nwhere\n    T: Clone,\n{\n    a\n}\n",
    )
    .unwrap();
    assert_eq!(
        one.items[0].signature,
        "fn f<T>(a: u32, b: T) -> u32 where T: Clone"
    );
    assert_eq!(one.items[0].signature, multi.items[0].signature);
    assert_eq!(one.items[0].body_hash, multi.items[0].body_hash);

    // rustfmt's trailing commas in a multi-line call or field list do not change the body.
    let one = outline::parse(b"fn f() { g(a, b) }\nenum E { B { x: u8 } }").unwrap();
    let multi =
        outline::parse(b"fn f() {\n    g(\n        a,\n        b,\n    )\n}\nenum E {\n    B {\n        x: u8,\n    },\n}\n").unwrap();
    assert_eq!(one.items[0].body_hash, multi.items[0].body_hash);
    assert_eq!(one.items[1].body_hash, multi.items[1].body_hash);
}

/// Builds a repository with `.rs` files and sibling directories at every level of a deep path.
fn deep_repo(repo: &Repo) {
    let mut dir = String::new();
    for level in ["a", "b", "c", "d"] {
        dir = if dir.is_empty() {
            level.to_string()
        } else {
            format!("{dir}/{level}")
        };
        repo.write(
            &format!("{dir}/f.rs"),
            &format!("pub fn at_{level}() {{}}\n"),
        );
        repo.write(
            &format!("{dir}/../side_{level}/s.rs"),
            &format!("pub struct Side{level};\n"),
        );
    }
    repo.write("a/b/c/d/deep.rs", "pub fn deep() -> u32 { 1 }\n");
    repo.write("top.rs", "fn top() {}\n");
    repo.write("README.md", "not rust\n");
}

#[test]
fn edit_in_deep_directory_costs_one_path() {
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    deep_repo(&repo);
    let t1 = repo.commit();
    let mut ix = repo.index(store.path());
    ix.derive(&t1).unwrap();
    // Root, a, b, c, d and the four side directories; ten files.
    assert_eq!(
        ix.stats,
        Stats {
            blobs_parsed: 10,
            blobs_reused: 0,
            nodes_built: 9,
            nodes_reused: 0
        }
    );

    repo.write("a/b/c/d/deep.rs", "pub fn deep() -> u32 { 2 }\n");
    let t2 = repo.commit();
    let mut ix = repo.index(store.path());
    ix.derive(&t2).unwrap();
    // Only deep.rs is parsed, and only root, a, b, c and d are rebuilt. The side directories
    // are reused as whole subtrees; the files next to the path are reused by blob id.
    assert_eq!(
        ix.stats,
        Stats {
            blobs_parsed: 1,
            blobs_reused: 5,
            nodes_built: 5,
            nodes_reused: 4
        }
    );

    // Deriving again costs one lookup.
    let mut ix = repo.index(store.path());
    ix.derive(&t2).unwrap();
    assert_eq!(
        ix.stats,
        Stats {
            blobs_parsed: 0,
            blobs_reused: 0,
            nodes_built: 0,
            nodes_reused: 1
        }
    );

    // The diff reads only the nodes on the changed path and one pair of outlines.
    let diff = query::item_diff(&mut ix, &t1, &t2).unwrap();
    assert_eq!(diff.nodes_read, 10);
    assert_eq!(diff.outlines_read, 2);
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].path, "a/b/c/d/deep.rs");
    assert!(matches!(
        &diff.files[0].changes[..],
        [Change::Changed {
            signature: false,
            body: true,
            ..
        }]
    ));
}

#[test]
fn derivation_is_deterministic() {
    let repo = Repo::new();
    deep_repo(&repo);
    repo.write("src/lib.rs", SAMPLE);
    let tree = repo.commit();

    let (s1, s2) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let d1 = repo.index(s1.path()).derive(&tree).unwrap();
    let d2 = repo.index(s2.path()).derive(&tree).unwrap();
    assert_eq!(d1, d2);
    assert_eq!(
        store_files(s1.path()),
        store_files(s2.path()),
        "byte-identical stores"
    );

    // A clone of the repository, so a different object database, derives the same root.
    let clone = TempDir::new().unwrap();
    let status = Command::new("git")
        .args(["clone", "-q", "--no-local"])
        .arg(repo.path())
        .arg(clone.path())
        .status()
        .unwrap();
    assert!(status.success());
    let s3 = TempDir::new().unwrap();
    let mut ix = Index::new(
        GitSource::open(clone.path()).unwrap(),
        Store::open(s3.path()),
    );
    assert_eq!(ix.derive(&tree).unwrap(), d1);
}

fn store_files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push((
                    p.strip_prefix(root).unwrap().to_path_buf(),
                    fs::read(&p).unwrap(),
                ));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn same_blob_is_parsed_once() {
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    repo.write("x/a.rs", "pub fn shared() {}\n");
    repo.write("y/b.rs", "pub fn shared() {}\n");
    let t1 = repo.commit();
    let mut ix = repo.index(store.path());
    ix.derive(&t1).unwrap();
    assert_eq!((ix.stats.blobs_parsed, ix.stats.blobs_reused), (1, 1));

    repo.write("z/c.rs", "pub fn shared() {}\n");
    let t2 = repo.commit();
    let mut ix = repo.index(store.path());
    ix.derive(&t2).unwrap();
    assert_eq!((ix.stats.blobs_parsed, ix.stats.blobs_reused), (0, 1));
    assert_eq!((ix.stats.nodes_built, ix.stats.nodes_reused), (2, 2));
}

#[test]
fn item_diff_reports_added_removed_changed() {
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    repo.write(
        "src/lib.rs",
        "use std::fmt;\n\
         pub fn keep() {}\n\
         pub fn old_name(x: u32) -> u32 { x }\n\
         pub fn sig(a: u32) {}\n\
         pub fn body() -> u32 { 1 }\n\
         /// Old doc.\n\
         pub fn doc() {}\n\
         pub fn gone() {}\n\
         pub struct S;\n\
         impl S {\n    pub fn m(&self) {}\n}\n",
    );
    repo.write("src/moved.rs", "pub fn moved() {}\n");
    repo.write("src/dropped.rs", "pub fn dropped() {}\n");
    repo.write("other/untouched.rs", "pub fn untouched() {}\n");
    let t1 = repo.commit();

    repo.write(
        "src/lib.rs",
        "use std::fmt;\n\
         use std::io;\n\
         pub fn added() {}\n\
         pub fn keep() {}\n\
         pub fn new_name(x: u32) -> u32 { x }\n\
         pub fn sig(a: u32, b: u32) {}\n\
         pub fn body() -> u32 {\n    2\n}\n\
         /// New doc.\n\
         pub fn doc() {}\n\
         pub struct S;\n\
         impl S {\n    pub fn m(&self) {}\n}\n",
    );
    repo.remove("src/moved.rs");
    repo.write("src/renamed.rs", "pub fn moved() {}\n");
    repo.remove("src/dropped.rs");
    repo.write("src/fresh.rs", "pub fn fresh() {}\n");
    let t2 = repo.commit();

    let mut ix = repo.index(store.path());
    ix.derive(&t1).unwrap();
    ix.derive(&t2).unwrap();
    let diff = query::item_diff(&mut ix, &t1, &t2).unwrap();

    assert_eq!(
        summary(&diff),
        vec![
            (
                "src/dropped.rs".into(),
                FileStatus::Removed,
                s(&["-dropped"])
            ),
            ("src/fresh.rs".into(), FileStatus::Added, s(&["+fresh"])),
            (
                "src/lib.rs".into(),
                FileStatus::Modified,
                s(&[
                    "+use std::io",
                    "-old_name",
                    "-gone",
                    "+added",
                    "+new_name",
                    "~sig s=true b=false a=false",
                    "~body s=false b=true a=false",
                    "~doc s=false b=false a=true",
                ])
            ),
            (
                "src/renamed.rs".into(),
                FileStatus::Renamed {
                    from: "src/moved.rs".into(),
                    kept: None
                },
                vec![]
            ),
        ]
    );
    // `other/` has the same digest on both sides and is never read.
    assert_eq!(diff.nodes_read, 4);
}

/// Each file's path, status and changes in a compact form.
fn summary(diff: &ItemDiff) -> Vec<(String, FileStatus, Vec<String>)> {
    diff.files
        .iter()
        .map(|f| {
            let changes = f
                .changes
                .iter()
                .map(|c| match c {
                    Change::Added(it) => format!("+{}", it.qualified_name()),
                    Change::Removed(it) => format!("-{}", it.qualified_name()),
                    Change::Changed {
                        new,
                        signature,
                        body,
                        attrs,
                        ..
                    } => {
                        format!("~{} s={signature} b={body} a={attrs}", new.qualified_name())
                    }
                    Change::Moved {
                        from,
                        new,
                        signature,
                        attrs,
                        ..
                    } => format!(
                        ">{} from {from} s={signature} a={attrs}",
                        new.qualified_name()
                    ),
                    Change::UseAdded(u) => format!("+use {}", u.path),
                    Change::UseRemoved(u) => format!("-use {}", u.path),
                    Change::UseChanged { new, .. } => format!("~use {}", new.path),
                    Change::TopLevelAdded(t) => format!("+toplevel {}", t.label),
                    Change::TopLevelRemoved(t) => format!("-toplevel {}", t.label),
                    Change::TopLevelChanged { new, .. } => format!("~toplevel {}", new.label),
                })
                .collect();
            (f.path.clone(), f.status.clone(), changes)
        })
        .collect()
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// Commits `before`, then `after`, and returns the item diff between the two commits.
fn diff_files(before: &[(&str, &str)], after: &[(&str, &str)]) -> ItemDiff {
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    for (path, text) in before {
        repo.write(path, text);
    }
    let t1 = repo.commit();
    for (path, _) in before {
        repo.remove(path);
    }
    for (path, text) in after {
        repo.write(path, text);
    }
    let t2 = repo.commit();
    let mut ix = repo.index(store.path());
    query::item_diff(&mut ix, &t1, &t2).unwrap()
}

#[test]
fn item_diff_pairs_edited_renames_and_splits() {
    let old = "use std::fmt;\nuse std::io;\n\
               pub fn a() {}\npub fn b() {}\npub fn c() -> u32 { 1 }\npub fn d() {}\n";
    let diff = diff_files(
        &[
            ("tests/it/eth.rs", old),
            (
                "src/gone.rs",
                "pub fn x() {}\npub fn y() {}\npub fn w() {}\n",
            ),
        ],
        &[
            // Three of the four items moved here, one with a new body: a rename with edits.
            (
                "tests/it/eth/wire.rs",
                "use std::fmt;\nuse super::helpers;\n\
                 pub fn a() {}\npub fn b() {}\npub fn c() -> u32 { 2 }\n",
            ),
            // The fourth went to a new file with other items.
            (
                "tests/it/eth/nodes.rs",
                "use std::sync::Arc;\nuse std::fmt;\npub fn d() {}\npub fn e() {}\n",
            ),
            // Has one of the three items of `src/gone.rs`, below the threshold.
            ("src/other.rs", "pub fn x() {}\npub fn z() {}\n"),
        ],
    );
    assert_eq!(
        summary(&diff),
        vec![
            // Items that keep their body in another file are moves.
            ("src/gone.rs".into(), FileStatus::Removed, s(&["-y", "-w"])),
            (
                "src/other.rs".into(),
                FileStatus::Added,
                s(&[">x from src/gone.rs s=false a=false", "+z"])
            ),
            (
                "tests/it/eth/nodes.rs".into(),
                FileStatus::Added,
                s(&[">d from tests/it/eth.rs s=false a=false", "+e"])
            ),
            (
                "tests/it/eth/wire.rs".into(),
                FileStatus::Renamed {
                    from: "tests/it/eth.rs".into(),
                    kept: Some(75)
                },
                s(&[
                    "-use std::io",
                    "+use super::helpers",
                    "~c s=false b=true a=false"
                ])
            ),
        ]
    );
    // Whole-file additions and removals count their use edges instead of listing them.
    let uses: Vec<usize> = diff.files.iter().map(|f| f.uses).collect();
    assert_eq!(uses, [0, 0, 2, 0]);
}

#[test]
fn item_diff_reports_file_level_code() {
    let before = "//! Docs.\n\
                  #![allow(dead_code)]\n\
                  extern crate alloc;\n\
                  make_fn!(seven, 7);\n\
                  cfg_if::cfg_if! {\n    if #[cfg(unix)] { fn p() {} }\n}\n\
                  pub fn a() {}\n\
                  pub fn b() {}\n\
                  mod inner {\n    other!(1);\n}\n";
    let after = "#![allow(dead_code)]\n\
                 #![cfg(not(all(feature = \"fuzz\", dst)))]\n\
                 //! Docs.\n\
                 extern crate alloc;\n\
                 extern crate core as c;\n\
                 make_fn!(seven, 8);\n\
                 cfg_if::cfg_if! {\n    if #[cfg(windows)] { fn p() {} }\n}\n\
                 pub fn a() {}\n\
                 pub fn b() {}\n\
                 mod inner {\n    other!(2);\n}\n";
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
    assert_eq!(
        summary(&diff),
        vec![(
            "src/lib.rs".into(),
            FileStatus::Modified,
            s(&[
                "+toplevel #![cfg(not(all(feature = \"fuzz\", dst)))]",
                "+toplevel extern crate core as c",
                "~toplevel make_fn!",
                "~toplevel cfg_if::cfg_if!",
                // A macro call inside a module is part of the module body.
                "~inner s=false b=true a=false",
            ])
        )]
    );

    // Comments, whitespace and item order are still not changes.
    let moved = "//! Docs.\n\
                 #![allow(dead_code)]\n\
                 extern crate alloc; // the allocator\n\
                 make_fn!(seven,   7);\n\
                 cfg_if::cfg_if! {\n    if #[cfg(unix)] {\n        fn p() {}\n    }\n}\n\
                 pub fn b() {}\n\
                 // A comment.\n\
                 pub fn a() {}\n\
                 mod inner {\n    other!(1);\n}\n";
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", moved)]);
    assert!(diff.files.is_empty(), "{:?}", summary(&diff));
}

#[test]
fn item_diff_matches_same_name_items_by_content() {
    let before = "#[cfg(unix)]\nfn platform() -> u8 { 1 }\n\
                  #[cfg(not(unix))]\nfn platform() -> u8 { 2 }\n";
    let after = "#[cfg(windows)]\nfn platform() -> u8 { 3 }\n\
                 #[cfg(unix)]\nfn platform() -> u8 { 1 }\n\
                 #[cfg(not(unix))]\nfn platform() -> u8 { 2 }\n";
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
    assert_eq!(
        summary(&diff),
        vec![("src/lib.rs".into(), FileStatus::Modified, s(&["+platform"]))]
    );

    // With every attribute changed, an unchanged body still finds its pair.
    let after = "#[cfg(target_os = \"linux\")]\nfn platform() -> u8 { 1 }\n\
                 #[cfg(not(target_os = \"linux\"))]\nfn platform() -> u8 { 2 }\n";
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
    assert_eq!(
        summary(&diff)[0].2,
        s(&[
            "~platform s=false b=false a=true",
            "~platform s=false b=false a=true"
        ])
    );
}

#[test]
fn item_diff_counts_field_docs_and_attrs_as_attrs() {
    let before = "pub struct S {\n    /// Old.\n    pub a: u32,\n    b: u8,\n}\n\
                  pub enum E {\n    /// Old.\n    A,\n    B { x: u8 },\n}\n";
    let after = "pub struct S {\n    /// New.\n    ///\n    /// More.\n    pub a: u32,\n    \
                 #[serde(default)]\n    b: u8,\n}\n\
                 pub enum E {\n    /// New.\n    A,\n    B {\n        /// Field.\n        x: u8,\n    },\n}\n";
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
    assert_eq!(
        summary(&diff)[0].2,
        s(&["~S s=false b=false a=true", "~E s=false b=false a=true"])
    );

    // A field type is still part of the body.
    let typed = before.replace("b: u8", "b: u16");
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", &typed)]);
    assert_eq!(summary(&diff)[0].2, s(&["~S s=false b=true a=false"]));
}

#[test]
fn item_diff_does_not_mark_removals_for_a_macro_that_the_file_does_not_call() {
    // reth 79d0f92910, crates/node/core/src/version.rs: a `#[macro_export]` macro that builds
    // an expression is added and `default_reth_version_metadata` is removed. No call in the
    // file can generate the removed function.
    let before = "pub fn default_reth_version_metadata() -> Consts {\n    Consts { a: 1 }\n}\n";
    let after = "#[macro_export]\nmacro_rules! reth_version_metadata {\n    () => {\n        \
                 $crate::version::Consts { a: env!(\"A\") }\n    };\n}\n";
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
    assert_eq!(
        summary(&diff)[0].2,
        s(&["-default_reth_version_metadata", "+reth_version_metadata"])
    );
    assert!(!diff.files[0].macros_changed);

    // A call of the new macro in a module, impl or trait may generate it.
    let called = format!("{after}impl Consts {{\n    reth_version_metadata!();\n}}\n");
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", &called)]);
    assert!(diff.files[0].macros_changed);
}

#[test]
fn item_diff_marks_removals_that_macros_may_now_generate() {
    let before = "pub struct V1 { a: u8 }\npub struct V2 { a: u8, b: u8 }\npub fn keep() {}\n";
    // A macro defined in another file is not expanded.
    let after = "payload!(V1 {});\npayload!(V2 { b: u8 });\npub fn keep() {}\n";
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
    assert_eq!(
        summary(&diff)[0].2,
        s(&["-V1", "-V2", "+toplevel payload!", "+toplevel payload!"])
    );
    assert!(diff.files[0].macros_changed);

    // Neither is a local macro with a fragment that the expander does not support.
    let after = "macro_rules! payload {\n    ($i:item) => { $i };\n}\n\
                 payload!(pub struct V1 { a: u8 });\npub struct V2 { a: u8, b: u8 }\n\
                 pub fn keep() {}\n";
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
    assert_eq!(
        summary(&diff)[0].2,
        s(&["-V1", "+payload", "+toplevel payload!"])
    );
    assert!(diff.files[0].macros_changed);

    // A local macro that it expands generates the items, so they are not removed.
    let after = "macro_rules! payload {\n    ($name:ident { $($f:ident: $t:ty),* }) => {\n        \
                 pub struct $name { a: u8, $($f: $t),* }\n    };\n}\n\
                 payload!(V1 {});\npayload!(V2 { b: u8 });\npub fn keep() {}\n";
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
    assert_eq!(
        summary(&diff)[0].2,
        s(&["+payload", "+toplevel payload!", "+toplevel payload!"])
    );

    // Without macro changes, a removal is a plain removal.
    let diff = diff_files(
        &[("src/lib.rs", before)],
        &[("src/lib.rs", "pub struct V1 { a: u8 }\npub fn keep() {}\n")],
    );
    assert_eq!(summary(&diff)[0].2, s(&["-V2"]));
    assert!(!diff.files[0].macros_changed);
}

#[test]
fn item_diff_matches_impl_with_new_generics() {
    let before =
        "pub struct Foo;\nimpl Foo {\n    pub fn a(&self) {}\n    pub fn b(&self) -> u8 { 1 }\n}\n";
    let after = "pub struct Foo<T>(T);\nimpl<T> Foo<T> {\n    pub fn a(&self) {}\n    \
                 pub fn b(&self) -> u8 { 2 }\n}\n";
    let diff = diff_files(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
    assert_eq!(
        summary(&diff)[0].2,
        s(&[
            "~Foo s=true b=false a=false",
            "~impl Foo<T> s=true b=false a=false",
            "~Foo<T>::b s=false b=true a=false",
        ])
    );
}

#[test]
fn refs_and_defs() {
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    repo.write("src/lib.rs", "pub mod net;\npub mod disk;\n");
    repo.write("src/net.rs", "pub struct Config { pub port: u16 }\n");
    repo.write(
        "src/disk.rs",
        "pub struct Config { pub path: String }\npub fn helper() {}\n",
    );
    repo.write(
        "crates/util-lib/src/lib.rs",
        "pub mod text {\n    pub fn helper() {}\n}\n",
    );
    repo.write(
        "src/main.rs",
        "use crate::net::Config;\nuse util_lib::text::helper;\n\
         // Config in a comment\n\
         fn main() {\n    let c = Config { port: 1 };\n    let s = \"Config\";\n}\n",
    );
    let tree = repo.commit();
    let mut ix = repo.index(store.path());
    ix.derive(&tree).unwrap();

    let refs = query::refs(&mut ix, &tree, "Config").unwrap();
    let got: Vec<(&str, Vec<u32>)> = refs
        .iter()
        .map(|r| (r.path.as_str(), r.lines.iter().map(|(l, _)| *l).collect()))
        .collect();
    assert_eq!(
        got,
        [
            ("src/disk.rs", vec![1]),
            ("src/main.rs", vec![1, 5]),
            ("src/net.rs", vec![1])
        ]
    );
    assert_eq!(refs[1].lines[1].1, "let c = Config { port: 1 };");

    // With the `use` edge of main.rs, net::Config ranks first.
    let defs = query::defs(&mut ix, &tree, "Config", Some("src/main.rs")).unwrap();
    let got: Vec<(&str, &str)> = defs.iter().map(|d| (d.path.as_str(), d.reason)).collect();
    assert_eq!(
        got,
        [
            ("src/net.rs", "use in from file"),
            ("src/disk.rs", "same crate")
        ]
    );

    // A path into another crate of the workspace matches by crate dir name.
    let defs = query::defs(&mut ix, &tree, "helper", Some("src/main.rs")).unwrap();
    let got: Vec<(&str, &str)> = defs.iter().map(|d| (d.path.as_str(), d.reason)).collect();
    assert_eq!(
        got,
        [
            ("crates/util-lib/src/lib.rs", "use from other crate"),
            ("src/disk.rs", "same crate")
        ]
    );

    // A qualified name filters by module path.
    let defs = query::defs(&mut ix, &tree, "disk::Config", None).unwrap();
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].path, "src/disk.rs");

    let hits = query::symbols(&mut ix, &tree, "conf").unwrap();
    assert_eq!(hits.len(), 2);
    assert!(
        hits.iter()
            .all(|h| h.item.kind == Kind::Struct && h.score == 2)
    );
    let fuzzy = query::symbols(&mut ix, &tree, "cfg").unwrap();
    assert_eq!(fuzzy.len(), 2, "subsequence match");
}

#[test]
fn defs_raw_identifiers_and_missing_from_file() {
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    repo.write("src/lib.rs", "pub fn r#match() {}\nfn c() { r#match(); }\n");
    let tree = repo.commit();
    let mut ix = repo.index(store.path());
    ix.derive(&tree).unwrap();
    for name in ["match", "r#match", "crate::r#match"] {
        let defs = query::defs(&mut ix, &tree, name, None).unwrap();
        assert_eq!(defs.len(), 1, "{name}");
        assert_eq!(defs[0].item.name, "r#match");
    }

    // A `--from` file that does not exist is a warning, not a silent no-op.
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["defs", "HEAD", "match", "--from", "src/nope.rs"])
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "nanoanalyzer: warning: no .rs file `src/nope.rs` at HEAD; ranking without --from\n"
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("src/lib.rs:1  fn r#match"));
}

#[test]
fn cli_item_diff_and_outline() {
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    repo.write("src/lib.rs", "pub fn a(x: u32) {}\n");
    repo.commit();
    repo.write("src/lib.rs", "pub fn a(x: u64) {}\npub fn b() {}\n");
    repo.commit();

    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
            .arg("-C")
            .arg(repo.path())
            .args(args)
            .env("NANOANALYZER_STORE", store.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let diff = run(&["item-diff", "HEAD~1", "HEAD"]);
    assert_eq!(
        diff,
        "src/lib.rs (modified)\n  \
         + fn b  pub fn b()\n  \
         ~ fn a [signature]  `pub fn a(x: u32)` -> `pub fn a(x: u64)`  :1\n\
         # 1 files: 1 added, 0 removed, 1 changed items\n"
    );
    assert_eq!(
        run(&["outline", "HEAD", "src/lib.rs"]),
        "    1  pub fn a(x: u64)\n    2  pub fn b()\n"
    );
}

#[test]
fn cli_json_output() {
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    repo.write("src/lib.rs", "pub fn a(x: u32) {}\npub fn gone() {}\n");
    repo.write("src/old.rs", "pub fn kept() {}\n");
    repo.commit();
    repo.write(
        "src/lib.rs",
        "#![allow(dead_code)]\nuse std::fmt;\npub fn a(x: u64) {}\npub fn b() {}\n\
         fn c() { let s = \"q\\\"\\\\\"; b(); }\n",
    );
    repo.remove("src/old.rs");
    repo.write("src/new.rs", "pub fn kept() {}\n");
    repo.commit();

    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
            .arg("-C")
            .arg(repo.path())
            .arg("--format")
            .arg("json")
            .args(args)
            .env("NANOANALYZER_STORE", store.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    // The first run derives both trees from an empty store, so the counters are known.
    assert_eq!(
        run(&["item-diff", "HEAD~1", "HEAD"]),
        concat!(
            r#"{"version":2,"command":"item-diff","from":"HEAD~1","to":"HEAD","files":["#,
            r#"{"path":"src/lib.rs","status":"modified","renamed_from":null,"kept":null,"changes":["#,
            r#"{"op":"+","kind":"use","path":"std::fmt","alias":null,"glob":false,"container":[],"line":2,"vis":""},"#,
            r#"{"op":"-","kind":"fn","name":"gone","qualified_name":"gone","container":[],"signature":"pub fn gone()","line":2,"generated":false,"may_be_macro_generated":false},"#,
            r##"{"op":"+","kind":"toplevel","label":"#![allow(dead_code)]","line":1},"##,
            r#"{"op":"+","kind":"fn","name":"b","qualified_name":"b","container":[],"signature":"pub fn b()","line":4,"generated":false},"#,
            r#"{"op":"+","kind":"fn","name":"c","qualified_name":"c","container":[],"signature":"fn c()","line":5,"generated":false},"#,
            r#"{"op":"~","kind":"fn","name":"a","qualified_name":"a","container":[],"old_qualified_name":"a","#,
            r#""signature":"pub fn a(x: u64)","old_signature":"pub fn a(x: u32)","line":3,"generated":false,"changed":["signature"]}"#,
            r#"],"use_edges":0},"#,
            r#"{"path":"src/new.rs","status":"renamed","renamed_from":"src/old.rs","kept":null,"changes":[],"use_edges":0}],"#,
            r#""totals":{"files":2,"added":3,"removed":1,"changed":1,"moved":0},"#,
            r#""stats":{"blobs_parsed":3,"blobs_reused":0,"nodes_built":0,"nodes_reused":0,"nodes_read":4,"outlines_read":4}}"#,
            "\n"
        )
    );
    // `item-diff` derives no symbol tree, so `defs` derives HEAD from the outlines it left.
    assert_eq!(
        run(&["defs", "HEAD", "b", "--from", "src/lib.rs"]),
        concat!(
            r#"{"version":2,"command":"defs","rev":"HEAD","name":"b","from":"src/lib.rs","hits":["#,
            r#"{"path":"src/lib.rs","line":4,"kind":"fn","name":"b","qualified_name":"b","container":[],"#,
            r#""signature":"pub fn b()","rank":0,"reason":"same file"}],"#,
            r#""stats":{"blobs_parsed":0,"blobs_reused":2,"nodes_built":2,"nodes_reused":0,"#,
            r#""nodes_read":6,"outlines_read":2,"blobs_read":0}}"#,
            "\n"
        )
    );
    // Line text is escaped.
    assert_eq!(
        run(&["refs", "HEAD", "b"]),
        concat!(
            r#"{"version":2,"command":"refs","rev":"HEAD","ident":"b","files":[{"path":"src/lib.rs","lines":["#,
            r#"{"line":4,"text":"pub fn b() {}"},{"line":5,"text":"fn c() { let s = \"q\\\"\\\\\"; b(); }"}]}],"#,
            r#""stats":{"blobs_parsed":0,"blobs_reused":0,"nodes_built":0,"nodes_reused":1,"#,
            r#""nodes_read":2,"outlines_read":1,"blobs_read":1}}"#,
            "\n"
        )
    );
    let index = run(&["index", "HEAD"]);
    assert!(
        index.starts_with(r#"{"version":2,"command":"index","rev":"HEAD","root":""#),
        "{index}"
    );

    // Commands without JSON output reject the flag.
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["--format", "json", "outline", "HEAD", "src/lib.rs"])
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "nanoanalyzer: --format json is not supported for outline\n"
    );
}

/// The parser recurses with the nesting of the code. On the 8 MB main thread, a file with
/// 10000 nested parentheses overflowed the stack, and the abort stopped every command on the
/// repository, since each command derives the whole tree. Files that nest over
/// `nesting::MAX_NESTING` are now refused before parsing (see
/// `code_nested_over_the_limit_fails_with_one_line`), so this checks the deepest parentheses
/// under the limit; 10000 is over it.
#[test]
fn deeply_nested_code_does_not_overflow_the_stack() {
    let repo = Repo::new();
    let n = 4_000;
    repo.write(
        "src/lib.rs",
        &format!(
            "pub fn f() -> u8 {{ {}1{} }}\n",
            "(".repeat(n),
            ")".repeat(n)
        ),
    );
    repo.commit();
    let store = TempDir::new().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["outline", "HEAD", "src/lib.rs"])
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "    1  pub fn f() -> u8\n"
    );
}

/// Code that nests over `nesting::MAX_NESTING` is refused before parsing with one line that
/// names the file and the line where it nests deepest, and the command exits with status 1.
#[test]
fn code_nested_over_the_limit_fails_with_one_line() {
    let repo = Repo::new();
    let n = 10_000;
    repo.write("src/a.rs", "pub fn a() {}\n");
    repo.write(
        "src/deep/lib.rs",
        &format!(
            "pub fn f() -> u8 {{\n    {}1{}\n}}\n",
            "(".repeat(n),
            ")".repeat(n)
        ),
    );
    repo.commit();
    let store = TempDir::new().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["outline", "HEAD", "src/a.rs"])
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "nanoanalyzer: src/deep/lib.rs:2: code nests too deeply to parse \
         (nesting 10009, limit 4096)\n"
    );
}

/// A macro whose expansion defines it again and calls it expands without end. rustc stops at
/// its recursion limit with an error on the call; the expander recursed into each expansion
/// until the parse process overflowed its stack, and the command failed.
#[test]
fn a_macro_that_redefines_and_calls_itself_does_not_stop_the_command() {
    let repo = Repo::new();
    let rules = "($d:tt $($b:tt)*) => { macro_rules! q { $($b)* } q!{ $d $($b)* } }";
    repo.write(
        "src/lib.rs",
        &format!("macro_rules! q {{ {rules} }}\nq!{{ $ {rules} }}\npub struct Z;\n"),
    );
    repo.commit();
    let store = TempDir::new().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["outline", "HEAD", "src/lib.rs"])
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("pub struct Z"));
}

/// Runs `index HEAD` on a repository whose `src/x.rs` holds `text`, and returns how the
/// command ended if it did not refuse the file with one line, as for any code that nests over
/// `nesting::MAX_NESTING`.
fn not_refused(name: &str, text: &str) -> Option<String> {
    let repo = Repo::new();
    repo.write("src/a.rs", "pub fn a() {}\n");
    repo.write("src/x.rs", text);
    repo.commit();
    let store = TempDir::new().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["index", "HEAD"])
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let refused = out.status.code() == Some(1)
        && out.stdout.is_empty()
        && stderr.starts_with("nanoanalyzer: src/x.rs:1: code nests too deeply to parse (nesting ")
        && stderr.ends_with(", limit 4096)\n")
        && stderr.lines().count() == 1;
    (!refused).then(|| format!("{name}: {:?}: {stderr}", out.status))
}

/// The nesting bound counted only the groups of a macro call's token tree, since the parser
/// does not read those tokens, and nothing of `#` and `#!`. But the parser reads a token tree
/// as code where it takes no macro call: after a field name (`x.y!(..)`), in a field list, for
/// `macro_rules! m (..)` in an expression, and for `do yeet !(..)`. And `#` or `#!` that start
/// no attribute nest. So these files of 200000 levels had a bound of 6 to 12, were parsed, and
/// overflowed the 32 MB stack of the parse thread (SIGABRT).
#[test]
fn tokens_that_the_parser_reads_as_code_count_toward_the_limit() {
    let n = 200_000;
    let deep = format!("{}x", "!".repeat(n));
    let inputs = [
        ("field", format!("fn f() {{ x.y !({deep}) }}\n")),
        ("field list", format!("struct S {{ y !{{ {deep} }} }}\n")),
        (
            "macro_rules in an expression",
            format!("fn f() {{ let _ = macro_rules! y ( {deep} ); }}\n"),
        ),
        ("yeet", format!("fn f() {{ do yeet !({deep}) }}\n")),
        ("#!", format!("fn f() {{ if {}x {{}} }}\n", "#! ".repeat(n))),
    ];
    let failed: Vec<String> = inputs
        .iter()
        .filter_map(|(name, text)| not_refused(name, text))
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The nesting bound ends a run where it takes every construct to have ended, but the parser
/// went on past these points: it takes a `;`, `,` or `=>` that follows an operator or keyword
/// into an error node and goes on (`! ; %`, `f(=> =>`, `x = a < b > ; = ...`); it leaves a
/// match arm's pattern at the first token that is not one (`|| yield`), and reads the rest as
/// an expression; a `}` in closure parameters or in a `let` pattern does not end them; and the
/// bars after `for<'a>` or `async move` open closures. These files had a bound of 6 to 15, were
/// parsed, and overflowed the stack of the parse thread when parsing or freeing (SIGABRT).
#[test]
fn runs_end_only_where_the_parser_has_ended_every_construct() {
    let n = 200_000;
    let inputs = [
        (
            "`;` after `!`",
            format!("fn f() {{ {}x }}\n", "! ; % ".repeat(1_000_000)),
        ),
        (
            "`=>` in arguments",
            format!("fn f() {{ f({}x) }}\n", "=> ".repeat(1_000_000)),
        ),
        (
            "`;` after a comparison",
            format!("fn f() {{ x{} x }}\n", " = a < b > ;".repeat(n)),
        ),
        (
            "`|` after the pattern",
            format!("fn f() {{ match x {{ {}}} }}\n", "|| yield ".repeat(n)),
        ),
        (
            "`}` in a `let` pattern",
            format!("fn f() {{ if {}x {{}} }}\n", "let S {} yield if ".repeat(n)),
        ),
        (
            "`}` in closure parameters",
            format!(
                "fn f() {{ if S {{}} {}x }}\n",
                "async move | 'a z S {} ".repeat(n)
            ),
        ),
        (
            "closure binders",
            format!("fn f() {{ let _ = {}x; }}\n", "for<'a> |a, b| ".repeat(n)),
        ),
    ];
    let failed: Vec<String> = inputs
        .iter()
        .filter_map(|(name, text)| not_refused(name, text))
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// At each closing bracket, the nesting scan looked down its stack of groups for a bracket, past
/// every `<` group still open. With many `<` open outside any bracket, that took time quadratic
/// in them before the file was refused: this 1.5 MB file took 34 s in a release build.
#[test]
fn the_nesting_scan_takes_linear_time() {
    let n = 300_000;
    let text = format!("type T = {}{};\n", "a<".repeat(n), "(b)".repeat(n));
    let repo = Repo::new();
    repo.write("src/x.rs", &text);
    repo.commit();
    let store = TempDir::new().unwrap();
    let start = std::time::Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["index", "HEAD"])
        .env("NANOANALYZER_STORE", store.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("no exit within {deadline:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut stderr).unwrap();
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert_eq!(
        stderr,
        "nanoanalyzer: src/x.rs:1: code nests too deeply to parse (nesting 1200004, limit 4096)\n"
    );
}

/// Random repeated units over a vocabulary of tokens found more runs that ended too early,
/// also after the first fixes: a `..=` in a `let` pattern ended the pattern as a `=` does; the
/// `]` of an attribute counted as the end of an operand before `=>`, which the parser splits
/// into `=` and `>`; the parser reads the bar after a struct literal as an operator, where the
/// scan took it to open closure parameters; and the parser reads a contextual keyword such as
/// `yeet` as a name, so the bar after it is an operator too. Fuzzed files of 200 such units
/// had a bound of 13 to 17, and these of 200000 units overflowed the stack of the parse thread
/// (SIGABRT).
#[test]
fn runs_found_by_fuzzing_end_only_where_the_parser_has_ended_every_construct() {
    let n = 200_000;
    let inputs = [
        (
            "`..=` in a `let` pattern",
            format!("fn f() {{ x.y({}x) }}\n", "let ..= S {} ".repeat(n)),
        ),
        (
            "`=>` after an attribute",
            format!("fn f() {{ if {}x {{}} }}\n", "== x? || #[a] => ".repeat(n)),
        ),
        (
            "`|` after a struct literal",
            format!("fn f() {{ {}() }}\n", "S {} | | unsafe S {} ".repeat(n)),
        ),
        (
            "`|` after `yeet`",
            format!("fn f() {{ {}() }}\n", "S {} yeet | | ".repeat(n)),
        ),
    ];
    let failed: Vec<String> = inputs
        .iter()
        .filter_map(|(name, text)| not_refused(name, text))
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `ra_ap_syntax` frees each parse tree on a thread of its own, which it starts with the
/// default stack size, and freeing a tree recurses with its depth. That thread holds the last
/// reference to a tree when the tree is parsed and used while the thread sleeps between its
/// batches, so a deep tree overflowed the 2 MB stack of that thread and aborted the command,
/// even though the command thread had a 1 GB stack. Files of 4000 nested blocks, near
/// `nesting::MAX_NESTING`, parse within one sleep of that thread, and a large file after them
/// keeps the run going until that thread frees them. 20000 levels overflowed in a release
/// build; at 4000 the 2 MB default holds the tree, also in a test build, where the parser and
/// rowan are optimized (see `Cargo.toml`).
#[test]
fn deep_trees_are_freed_without_overflowing_the_stack() {
    let repo = Repo::new();
    repo.write("src/a.rs", "pub fn a() {}\n");
    let n = 4_000;
    let deep = format!("pub fn f() {{ {}{} }}\n", "{ ".repeat(n), "} ".repeat(n));
    for i in 0..10 {
        repo.write(&format!("src/b{i}.rs"), &deep);
    }
    let many: String = (0..20_000)
        .map(|i| format!("pub fn z{i}() {{}}\n"))
        .collect();
    repo.write("src/z.rs", &many);
    repo.commit();
    let store = TempDir::new().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["outline", "HEAD", "src/b9.rs"])
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "    1  pub fn f()\n");
}

/// The tree that a call of a local macro expands to is parsed in `outline`, and its `Parse` is
/// dropped while it holds the last reference, so `ra_ap_syntax` always frees that tree on its
/// own thread, whatever the timing. A large file after it keeps the run going until that thread
/// wakes. The expansion nests 4000 deep, near `nesting::MAX_NESTING`, so this fails if that
/// thread cannot free the deepest tree that the limit admits.
#[test]
fn a_deep_macro_expansion_is_freed_without_overflowing_the_stack() {
    let repo = Repo::new();
    repo.commit();
    let n = 4_000;
    repo.write(
        "src/m.rs",
        &format!(
            "macro_rules! m {{ ($($t:tt)*) => {{ pub fn g() $($t)* }}; }}\nm!({}{});\n",
            "{ ".repeat(n),
            "} ".repeat(n)
        ),
    );
    let many: String = (0..20_000)
        .map(|i| format!("pub fn z{i}() {{}}\n"))
        .collect();
    repo.write("src/z.rs", &many);
    repo.commit();
    let store = TempDir::new().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["item-diff", "HEAD~1", "HEAD"])
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let out = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.starts_with(
            "src/m.rs (added)\n  \
             + macro_rules m  macro_rules! m\n  \
             + fn g  pub fn g()  (from a macro call)\n"
        ),
        "{}",
        &out[..out.len().min(300)]
    );
}

/// Runs `index HEAD` on a repository whose `src/x.rs` holds `text`, with every nesting bound
/// forged to 1 (`NANOANALYZER_TEST_FORGE_NESTING`, a hook of test builds), as if the scan of
/// `src/nesting.rs` missed the shape. Returns how the command ended if it did not stop with one
/// line that names the file and says that the parser overflowed its stack.
fn missed_shape(name: &str, text: &str) -> Option<String> {
    let repo = Repo::new();
    repo.write("src/a.rs", "pub fn a() {}\n");
    repo.write("src/x.rs", text);
    repo.commit();
    let store = TempDir::new().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["index", "HEAD"])
        .env("NANOANALYZER_STORE", store.path())
        .env("NANOANALYZER_TEST_FORGE_NESTING", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let clean = out.status.code() == Some(1)
        && out.stdout.is_empty()
        && stderr == "nanoanalyzer: src/x.rs: the parser overflowed its stack\n";
    (!clean).then(|| format!("{name}: {:?}: {stderr}", out.status))
}

/// The nesting bound is read from tokens, and it must follow the recursion of the parser,
/// including its error recovery. Rounds 6 and 7 found shapes that it missed, and each one
/// overflowed the stack of the parse thread and aborted the command (SIGABRT), which also lost
/// every other file of an `index` run. This forges the bound of deep code to 1, as for a shape
/// that the scan misses, and requires a one-line error instead of an abort.
#[test]
fn a_shape_that_the_nesting_bound_misses_fails_with_one_line() {
    let n = 1_000_000;
    let failed: Vec<String> = [
        (
            "parentheses",
            format!("fn f() {{ {}1{} }}\n", "(".repeat(n), ")".repeat(n)),
        ),
        (
            "blocks",
            format!("fn f() {}{}\n", "{".repeat(n), "}".repeat(n)),
        ),
        (
            "prefix operators",
            format!("fn f() {{ {}1 }}\n", "!".repeat(n)),
        ),
    ]
    .iter()
    .filter_map(|(name, text)| missed_shape(name, text))
    .collect();
    assert!(failed.is_empty(), "{failed:#?}");
}

/// The same for a macro expansion: the call's token tree parses on the parse thread, but its
/// expansion, a body that nests as deeply, takes more stack per level, and overflowed.
#[test]
fn a_macro_expansion_that_the_nesting_bound_misses_fails_with_one_line() {
    let n = 100_000;
    let text = format!(
        "macro_rules! m {{ ($($t:tt)*) => {{ pub fn g() {{ $($t)* }} }}; }}\nm!({}1{});\n",
        "(".repeat(n),
        ")".repeat(n)
    );
    let failed = missed_shape("expansion", &text);
    assert!(failed.is_none(), "{failed:#?}");
}

/// The CLI parses in a child process (`src/worker.rs`), the library in its own process. Both
/// must write byte-identical records, also for macro expansions, deep code and invalid UTF-8.
#[test]
fn the_parse_process_writes_the_records_of_parsing_in_process() {
    let repo = Repo::new();
    deep_repo(&repo);
    repo.write("src/lib.rs", SAMPLE);
    repo.write(
        "src/m.rs",
        "macro_rules! m { ($n:ident) => { pub fn $n() {} }; }\nm!(g);\n",
    );
    repo.write(
        "src/deep.rs",
        &format!(
            "pub fn f() {{ {}{} }}\n",
            "{ ".repeat(4_000),
            "} ".repeat(4_000)
        ),
    );
    fs::write(repo.path().join("src/bad.rs"), b"pub fn \xff() {}\n").unwrap();
    let tree = repo.commit();
    let (cli, lib) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["index", "HEAD"])
        .env("NANOANALYZER_STORE", cli.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    repo.index(lib.path()).derive(&tree).unwrap();
    assert_eq!(store_files(cli.path()), store_files(lib.path()));
}

/// `ra_ap_syntax` frees trees on a thread of its own, a while after they were parsed, so a
/// parse process can die after it sent an outline, while it parses the next file. That file
/// must not fail for it: it is parsed again in a fresh process. The hook
/// `NANOANALYZER_TEST_ABORT_AFTER_ANSWER` of test builds makes the process abort after each
/// outline that it sends, so every file but the first meets a dead process.
#[test]
fn a_parse_process_that_dies_after_an_outline_does_not_fail_the_next_file() {
    let repo = Repo::new();
    repo.write("src/lib.rs", SAMPLE);
    for i in 0..5 {
        repo.write(&format!("src/f{i}.rs"), &format!("pub fn f{i}() {{}}\n"));
    }
    repo.commit();
    let index = |abort: bool| {
        let store = TempDir::new().unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"));
        cmd.arg("-C")
            .arg(repo.path())
            .args(["--stats", "index", "HEAD"])
            .env("NANOANALYZER_STORE", store.path());
        if abort {
            cmd.env("NANOANALYZER_TEST_ABORT_AFTER_ANSWER", "1");
        }
        cmd.output().unwrap()
    };
    let (want, got) = (index(false), index(true));
    assert!(want.status.success());
    assert!(
        got.status.success(),
        "{:?}: {}",
        got.status,
        String::from_utf8_lossy(&got.stderr)
    );
    assert_eq!(got.stdout, want.stdout);
    assert_eq!(got.stderr, want.stderr);
}

/// The pid of the parse process of the command `parent`, once it has started.
#[cfg(unix)]
fn parse_process_of(parent: u32) -> Option<u32> {
    let out = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,command="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).lines().find_map(|l| {
        let mut f = l.split_whitespace();
        let pid = f.next()?.parse().ok()?;
        let ppid: u32 = f.next()?.parse().ok()?;
        (ppid == parent && l.contains("__parse-worker")).then_some(pid)
    })
}

/// Whether process `pid` runs: it exists and is not a zombie.
#[cfg(unix)]
fn runs(pid: u32) -> bool {
    let out = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout);
    out.status.success() && !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

/// A command killed while its parse process parsed a large file left that process running,
/// with its memory, until the parse ended: seconds for a few MB, minutes near the 4 GiB limit.
/// It noticed the command's end only when it wrote the outline.
#[cfg(unix)]
#[test]
fn a_parse_process_ends_soon_after_its_command_is_killed() {
    use std::time::{Duration, Instant};
    let repo = Repo::new();
    // About 6 s of parsing in a test build, 3 s in a release build.
    let text: String = (0..150_000)
        .map(|i| {
            format!(
                "pub fn f{i}(x: u64) -> u64 {{ let a = x.wrapping_mul({i}) ^ (x >> 3); a + {i} }}\n"
            )
        })
        .collect();
    repo.write("src/x.rs", &text);
    repo.commit();
    let store = TempDir::new().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["index", "HEAD"])
        .env("NANOANALYZER_STORE", store.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let child = loop {
        if let Some(pid) = parse_process_of(command.id()) {
            break pid;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "no parse process"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    // The file is sent at once; let the child start parsing it.
    std::thread::sleep(Duration::from_millis(300));
    command.kill().unwrap();
    command.wait().unwrap();
    let killed = Instant::now();
    while runs(child) && killed.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let after = killed.elapsed();
    assert!(
        after < Duration::from_millis(1500),
        "the parse process ran {after:?} after its command was killed"
    );
}

/// A repository whose `HEAD` holds `top.rs` and `a.rs` under `depth` nested directories `d`,
/// and whose `HEAD~1` holds `top.rs` only. Written with `git fast-import`: a work tree that
/// deep may not fit the paths of the file system.
fn nested_dirs(depth: usize) -> Repo {
    use std::io::Write as _;
    let repo = Repo::new();
    let file =
        |path: &str, text: &str| format!("M 100644 inline {path}\ndata {}\n{text}\n", text.len());
    // Each commit of the stream goes on top of the one before.
    let commit = |files: &str| {
        format!("commit refs/heads/main\ncommitter t <t@t> 0 +0000\ndata 1\nc\n{files}\n")
    };
    let top = file("top.rs", "pub fn top() {}\n");
    let deep = file(&format!("{}a.rs", "d/".repeat(depth)), "pub fn a() {}\n");
    let stream = commit(&top) + &commit(&deep);
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["fast-import", "--quiet"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
    repo
}

/// Runs the CLI on `repo` with a fresh store, under `ulimit -s <stack_kb>` if given.
fn cli(repo: &Repo, stack_kb: Option<u32>, args: &[&str]) -> std::process::Output {
    let store = TempDir::new().unwrap();
    let limit = stack_kb.map_or(String::new(), |kb| format!("ulimit -s {kb} && "));
    Command::new("sh")
        .arg("-c")
        .arg(format!(r#"{limit}exec "$@""#))
        .arg("sh")
        .arg(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(args)
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap()
}

/// Deriving and querying recursed once per directory level on the main thread. Directories
/// 20000 deep overflowed its 8 MB stack and aborted the command (SIGABRT). Git itself stops at
/// 2048 levels (`core.maxTreeDepth`); deeper directories now fail with one line.
#[test]
fn directories_nested_over_the_limit_fail_with_one_line() {
    let failed: Vec<String> = [2_049, 20_000]
        .into_iter()
        .flat_map(|depth| {
            let repo = nested_dirs(depth);
            [vec!["index", "HEAD"], vec!["item-diff", "HEAD~1", "HEAD"]]
                .into_iter()
                .filter_map(move |args| {
                    let out = cli(&repo, None, &args);
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let clean = out.status.code() == Some(1)
                        && out.stdout.is_empty()
                        && stderr == "nanoanalyzer: directories nest deeper than 2048 levels\n";
                    (!clean).then(|| format!("{depth} {args:?}: {:?}: {stderr}", out.status))
                })
        })
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
}

/// Directories 2048 deep, the limit, work in every command, also under `ulimit -s 256`, where
/// 300 levels overflowed the main thread.
#[test]
fn directories_nested_to_the_limit_do_not_overflow_the_stack() {
    let repo = nested_dirs(2_048);
    let path = format!("{}a.rs", "d/".repeat(2_048));
    let mut failed = Vec::new();
    for stack in [None, Some(256)] {
        for (args, want) in [
            (
                vec!["outline", "HEAD", &path],
                "    1  pub fn a()\n".to_string(),
            ),
            (
                vec!["symbols", "HEAD", "a"],
                format!("{path}:1  fn a  pub fn a()\n"),
            ),
            (
                vec!["refs", "HEAD", "a"],
                format!(
                    "# syntactic candidates: identifier matches, names not resolved\n\
                     {path}:1: pub fn a() {{}}\n"
                ),
            ),
            (
                vec!["item-diff", "HEAD~1", "HEAD"],
                format!(
                    "{path} (added)\n  + fn a  pub fn a()\n\
                     # 1 files: 1 added, 0 removed, 0 changed items\n"
                ),
            ),
        ] {
            let out = cli(&repo, stack, &args);
            if !out.status.success() || String::from_utf8_lossy(&out.stdout) != want {
                failed.push(format!(
                    "{stack:?} {:?}: {:?}: {}{}",
                    &args[..1],
                    out.status,
                    String::from_utf8_lossy(&out.stderr),
                    String::from_utf8_lossy(&out.stdout)
                        .chars()
                        .filter(|c| *c != '/' && *c != 'd')
                        .collect::<String>(),
                ));
            }
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// Under an address-space limit (`ulimit -v`), a thread with a 1 GB stack may not start. Each
/// command ran on such a thread, and the thread on which `ra_ap_syntax` frees trees took
/// another 1 GB first, so every command failed below about 2.1 GB. The deep macro expansion is
/// freed on that thread, so the run also checks that its stack holds what the parse thread
/// parses. Linux only: macOS does not enforce `ulimit -v`.
#[cfg(target_os = "linux")]
#[test]
fn commands_run_under_an_address_space_limit() {
    let repo = Repo::new();
    repo.write("src/a.rs", "pub fn a() {}\n");
    let n = 4_000;
    repo.write(
        "src/m.rs",
        &format!(
            "macro_rules! m {{ ($($t:tt)*) => {{ pub fn g() $($t)* }}; }}\nm!({}{});\n",
            "{ ".repeat(n),
            "} ".repeat(n)
        ),
    );
    let many: String = (0..20_000)
        .map(|i| format!("pub fn z{i}() {{}}\n"))
        .collect();
    repo.write("src/z.rs", &many);
    repo.commit();
    let run = |limit: &str| {
        let store = TempDir::new().unwrap();
        Command::new("sh")
            .arg("-c")
            .arg(r#"ulimit -v "$0" && exec "$@""#)
            .arg(limit)
            .arg(env!("CARGO_BIN_EXE_nanoanalyzer"))
            .arg("-C")
            .arg(repo.path())
            .args(["index", "HEAD"])
            .env("NANOANALYZER_STORE", store.path())
            .output()
            .unwrap()
    };
    let want = run("unlimited");
    assert!(
        want.status.success(),
        "{}",
        String::from_utf8_lossy(&want.stderr)
    );
    let mut failed = Vec::new();
    for kb in ["400000", "1000000", "1800000"] {
        let out = run(kb);
        if !out.status.success() || out.stdout != want.stdout {
            failed.push(format!(
                "ulimit -v {kb}: {:?}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// `index HEAD` with a fresh store under `ulimit -v <kb>`.
#[cfg(target_os = "linux")]
fn index_under_limit(repo: &Repo, kb: &str) -> std::process::Output {
    let store = TempDir::new().unwrap();
    Command::new("sh")
        .arg("-c")
        .arg(r#"ulimit -v "$0" && exec "$@""#)
        .arg(kb)
        .arg(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["index", "HEAD"])
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap()
}

/// Under `ulimit -v`, `main` took 1 GB stacks for the command thread and the tree thread as
/// soon as both fit, with no room kept for the heap. Just above that limit, the command
/// thread's first allocations did not fit and the command aborted with `memory allocation of
/// N bytes failed`, where f11addb, with one 1 GB stack, ran from about 1.1 GB. Every limit from
/// 2.0 to 2.4 GB, in 20 MB steps, must give the digest of an unlimited run.
#[cfg(target_os = "linux")]
#[test]
fn commands_keep_room_for_the_heap_under_an_address_space_limit() {
    let repo = Repo::new();
    let many: String = (0..20_000)
        .map(|i| format!("pub fn z{i}() {{}}\n"))
        .collect();
    repo.write("src/z.rs", &many);
    repo.commit();
    let want = index_under_limit(&repo, "unlimited");
    assert!(want.status.success());
    let mut failed = Vec::new();
    for kb in (100..=120).map(|i| i * 20_000) {
        let out = index_under_limit(&repo, &kb.to_string());
        if !out.status.success() || out.stdout != want.stdout {
            failed.push(format!(
                "ulimit -v {kb}: {:?}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// Below the limits where a command thread fit, the command ran on the main thread, but the
/// thread on which `ra_ap_syntax` frees trees kept the 2 MB default stack. The tree of a macro
/// expansion is always freed on that thread, and an expansion holding a path of 8000 segments
/// parsed on the 8 MB main thread but overflowed the 2 MB thread, so the command aborted where
/// f11addb gave a one-line error. A path of 8000 segments is now over `nesting::MAX_NESTING`,
/// so the expansion holds the longest path under it. Every limit from 40 to 280 MB, in 40 MB
/// steps, must give the digest of an unlimited run or a one-line error, and the command must
/// run at one of them at least.
#[cfg(target_os = "linux")]
#[test]
fn commands_on_the_main_thread_fail_cleanly_under_an_address_space_limit() {
    let repo = Repo::new();
    repo.write("src/a.rs", "pub fn a() {}\n");
    repo.write(
        "src/m.rs",
        &format!(
            "macro_rules! m {{ ($($t:tt)*) => {{ pub fn g() $($t)* }}; }}\nm!({{ a{}; }});\n",
            "::a".repeat(1_300)
        ),
    );
    repo.commit();
    let want = index_under_limit(&repo, "unlimited");
    assert!(want.status.success());
    let mut failed = Vec::new();
    let mut ran = Vec::new();
    for kb in (1..=7).map(|i| i * 40_000) {
        let out = index_under_limit(&repo, &kb.to_string());
        let err = String::from_utf8_lossy(&out.stderr);
        let clean = out.status.code() == Some(1)
            && err.starts_with("nanoanalyzer: ")
            && err.lines().count() == 1;
        if out.status.success() && out.stdout == want.stdout {
            ran.push(kb);
        } else if !clean {
            failed.push(format!("ulimit -v {kb}: {:?}: {}", out.status, err.trim()));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
    assert!(!ran.is_empty());
}

/// Renaming many small files that share an item name, as the `fn main` of test programs, must
/// not hold a candidate pair for every removed and added file: that is quadratic memory, and
/// gigabytes on a long range of a large repository.
#[test]
fn rename_pairing_holds_candidates_linear_in_the_files() {
    const N: usize = 1000;
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    for i in 0..N {
        repo.write(
            &format!("old/t{i}.rs"),
            &format!("fn main() {{ let x = {i}; }}\n"),
        );
    }
    let t1 = repo.commit();
    for i in 0..N {
        repo.remove(&format!("old/t{i}.rs"));
        // Moved and edited: no blob pairs by content.
        repo.write(
            &format!("new/t{i}.rs"),
            &format!("fn main() {{ let y = {i}; }}\n"),
        );
    }
    let t2 = repo.commit();
    let mut ix = repo.index(store.path());
    ix.derive(&t1).unwrap();
    ix.derive(&t2).unwrap();
    let diff = query::item_diff(&mut ix, &t1, &t2).unwrap();
    let renamed = diff
        .files
        .iter()
        .filter(|f| matches!(f.status, FileStatus::Renamed { .. }))
        .count();
    assert_eq!(renamed, N, "every removed file pairs with an added one");
    assert!(
        diff.rename_candidates <= 100 * N as u64,
        "held {} candidate pairs for {N} renamed files",
        diff.rename_candidates
    );
}

/// From an empty store, `item-diff` of a one-file edit parses the two versions of that file,
/// not every file of both revisions: the cost follows the change, as `sem diff`'s does.
#[test]
fn cold_item_diff_parses_only_the_changed_files() {
    const FILES: usize = 200;
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    for i in 0..FILES {
        repo.write(
            &format!("src/m{}/f{i}.rs", i % 10),
            &format!("pub fn f{i}() {{}}\n"),
        );
    }
    repo.commit();
    repo.write("src/m7/f7.rs", "pub fn f7() { g(); }\n");
    repo.commit();
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["--stats", "item-diff", "HEAD~1", "HEAD"])
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "src/m7/f7.rs (modified)\n  ~ fn f7 [body]  :1\n# 1 files: 0 added, 0 removed, 1 changed items\n"
    );
    let stats = String::from_utf8_lossy(&out.stderr);
    let parsed = stats
        .lines()
        .find_map(|l| l.strip_prefix("derive: blobs parsed "))
        .and_then(|l| l.split(',').next())
        .unwrap_or_else(|| panic!("no derive line in {stats}"));
    assert_eq!(parsed, "2", "{stats}");
}

/// A file parsed for a query is written to the store once and not read back: one lookup that
/// misses, one write, no read.
#[test]
fn a_parsed_outline_is_not_read_back_from_the_store() {
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    repo.write("src/lib.rs", "pub fn a() {}\n");
    repo.commit();
    repo.write("src/lib.rs", "pub fn a() { b(); }\n");
    repo.commit();
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["item-diff", "HEAD~1", "HEAD"])
        .env("NANOANALYZER_STORE", store.path())
        .env("NANOANALYZER_COUNTERS", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    let io = err
        .lines()
        .find_map(|l| l.strip_prefix("counters: store reads "))
        .unwrap_or_else(|| panic!("no counters in {err}"));
    let io = io.split(';').next().unwrap();
    assert!(
        io.starts_with("0 (0 bytes), misses 2, writes 2 "),
        "store reads {io}"
    );
}

/// Indexing a commit after its parent reads from the store only the records it uses. Listing
/// the files to parse ahead reads none.
#[test]
fn checking_for_a_record_does_not_read_it() {
    let repo = Repo::new();
    let store = TempDir::new().unwrap();
    for i in 0..200 {
        repo.write(
            &format!("src/m{}/f{i}.rs", i % 10),
            &format!("pub fn f{i}() {{}}\n"),
        );
    }
    repo.commit();
    repo.write("src/m0/f0.rs", "pub fn f0() { g(); }\n");
    repo.commit();
    let run = |rev: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
            .arg("-C")
            .arg(repo.path())
            .args(["index", rev])
            .env("NANOANALYZER_STORE", store.path())
            .env("NANOANALYZER_COUNTERS", "1")
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    run("HEAD~1");
    let err = run("HEAD");
    let reads: u64 = err
        .lines()
        .find_map(|l| l.strip_prefix("counters: store reads "))
        .and_then(|l| l.split(' ').next())
        .unwrap_or_else(|| panic!("no counters in {err}"))
        .parse()
        .unwrap();
    // The nodes and names records of the 9 unchanged directories, and the outlines of the
    // changed directory's 19 unchanged files, which build its names record.
    assert_eq!(reads, 9 + 9 + 19, "{err}");
}

/// The CLI parses the files of a cold derivation in several processes at once. Its records are
/// byte-identical to those of a derivation that parses each file in this process, one after
/// another, and its work counters are the same.
#[test]
fn parsing_in_several_processes_gives_the_records_of_a_serial_parse() {
    let repo = Repo::new();
    for i in 0..40 {
        repo.write(
            &format!("crates/c{}/src/f{i}.rs", i % 4),
            &format!("//! File {i}.\nuse std::fmt;\npub struct S{i};\nimpl S{i} {{ pub fn new() -> Self {{ S{i} }} }}\nmacro_rules! m{i} {{ () => {{ fn g{i}() {{}} }} }}\nm{i}!();\n"),
        );
    }
    let tree = repo.commit();
    let (serial, parallel) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let mut ix = repo.index(serial.path());
    ix.derive(&tree).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo.path())
        .args(["--stats", "index", "HEAD"])
        .env("NANOANALYZER_STORE", parallel.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("derive: blobs parsed 40, reused 0; nodes built 10, reused 0"),
        "{err}"
    );
    assert_eq!(
        ix.stats,
        Stats {
            blobs_parsed: 40,
            blobs_reused: 0,
            nodes_built: 10,
            nodes_reused: 0
        }
    );
    let files = |root: &Path| {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for e in fs::read_dir(&dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    out.push((
                        p.strip_prefix(root).unwrap().to_path_buf(),
                        fs::read(&p).unwrap(),
                    ));
                }
            }
        }
        out.sort();
        out
    };
    let (a, b) = (files(serial.path()), files(parallel.path()));
    assert_eq!(a.len(), 40 + 2 * 10);
    assert!(a == b, "the stores differ");
}
