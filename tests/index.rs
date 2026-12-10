use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use nanoanalyzer::{
    outline::{self, Kind, Outline},
    query::{self, Change, FileStatus},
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
    let o = outline::parse(SAMPLE.as_bytes());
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
        outline::parse(SAMPLE.as_bytes()).encode(),
        o.encode(),
        "pure function of the bytes"
    );
}

#[test]
fn signature_ignores_layout() {
    let one = outline::parse(b"fn f<T>(a: u32, b: T) -> u32 where T: Clone { a }");
    let multi = outline::parse(
        b"fn f<T>(\n    a: u32,\n    b: T,\n) -> u32\nwhere\n    T: Clone,\n{\n    a\n}\n",
    );
    assert_eq!(
        one.items[0].signature,
        "fn f<T>(a: u32, b: T) -> u32 where T: Clone"
    );
    assert_eq!(one.items[0].signature, multi.items[0].signature);
    assert_eq!(one.items[0].body_hash, multi.items[0].body_hash);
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

    let summary: Vec<(String, FileStatus, Vec<String>)> = diff
        .files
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
                    Change::UseAdded(u) => format!("+use {}", u.path),
                    Change::UseRemoved(u) => format!("-use {}", u.path),
                })
                .collect();
            (f.path.clone(), f.status.clone(), changes)
        })
        .collect();

    let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        summary,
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
                    from: "src/moved.rs".into()
                },
                vec![]
            ),
        ]
    );
    // `other/` has the same digest on both sides and is never read.
    assert_eq!(diff.nodes_read, 4);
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
