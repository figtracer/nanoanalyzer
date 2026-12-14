//! `impact` and `tests`: what a change reaches, and which tests it selects.

use std::{fs, path::Path, process::Command};

use tempfile::TempDir;

const MANIFEST: &str = "[package]\nname = \"k\"\nedition = \"2021\"\n";

struct Repo {
    dir: TempDir,
    store: TempDir,
}

impl Repo {
    /// A repository with one commit of `files`.
    fn new(files: &[(&str, &str)]) -> Repo {
        let repo = Repo {
            dir: TempDir::new().unwrap(),
            store: TempDir::new().unwrap(),
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.commit(files);
        repo
    }

    /// Writes `files` into the working tree.
    fn write(&self, files: &[(&str, &str)]) {
        for (path, text) in files {
            let p = self.dir.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
    }

    fn commit(&self, files: &[(&str, &str)]) {
        self.write(files);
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
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn run(&self, args: &[&str]) -> String {
        run_in(self.dir.path(), self.store.path(), args)
    }
}

fn run_in(dir: &Path, store: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("NANOANALYZER_STORE", store)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The `cargo` commands that `tests` prints for the last commit.
fn cargo_lines(repo: &Repo) -> Vec<String> {
    let out = repo.run(&["tests", "HEAD~1..HEAD"]);
    let run = out.split("\nrun:\n").nth(1).expect("a run section");
    run.lines().skip(1).map(|l| l.trim().to_string()).collect()
}

/// A crate with two functions and a test of each.
const LIB: &str = "
pub fn a() -> u32 { 1 }
pub fn b() -> u32 { 2 }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uses_a() { assert_eq!(a(), 1); }
    #[test]
    fn uses_b() { assert_eq!(b(), 2); }
}
";

#[test]
fn a_body_change_selects_the_tests_that_call_it_and_no_other() {
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", LIB)]);
    repo.commit(&[("src/lib.rs", &LIB.replace("{ 1 }", "{ 1 + 0 }"))]);
    let out = repo.run(&["tests", "HEAD~1..HEAD"]);
    assert!(out.contains("certain   tests::uses_a"), "{out}");
    assert!(!out.contains("uses_b"), "{out}");
    assert_eq!(
        cargo_lines(&repo),
        ["cargo test -p k --lib -- 'tests::uses_a'"]
    );
}

#[test]
fn a_possible_module_pick_keeps_the_certain_test_it_covers() {
    // `possible` has an unknown attribute, so it may declare any test of `tests`, and it
    // calls `a` on a receiver of unknown type: a possible pick of the whole module.
    let lib = "
pub fn a() -> u32 { 1 }

#[cfg(test)]
mod tests {
    #[test]
    fn certain() { assert_eq!(super::a(), 1); }
    #[some_attr]
    fn possible(y: impl Sized) { y.a(); }
}
";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    repo.commit(&[("src/lib.rs", &lib.replace("{ 1 }", "{ 1 + 0 }"))]);
    let out = repo.run(&["tests", "HEAD~1..HEAD"]);
    assert!(out.contains("(1 certain, 1 possible)"), "{out}");
    assert!(out.contains("certain   tests::certain"), "{out}");
    assert!(out.contains("possible  tests::*"), "{out}");
}

#[test]
fn impact_shows_the_chain_to_the_change() {
    let lib = "pub fn a() -> u32 { 1 }\npub fn mid() -> u32 { a() }\npub fn top() -> u32 { mid() }\npub fn other() {}\n";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    repo.commit(&[("src/lib.rs", &lib.replace("{ 1 }", "{ 2 }"))]);
    let out = repo.run(&["impact", "HEAD~1..HEAD"]);
    assert!(out.contains("certain   k::top"), "{out}");
    assert!(out.contains("-> k::mid"), "{out}");
    assert!(!out.contains("k::other"), "{out}");
}

#[test]
fn a_method_with_an_unknown_receiver_is_a_possible_use() {
    let lib = "
pub struct S;
impl S { pub fn go(&self) -> u32 { 1 } }
pub fn make() -> S { S }
#[test]
fn t() { let s = make(); assert_eq!(s.go(), 1); }
";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    repo.commit(&[("src/lib.rs", &lib.replace("{ 1 }", "{ 2 }"))]);
    let out = repo.run(&["tests", "HEAD~1..HEAD"]);
    assert!(out.contains("  t  "), "{out}");
}

#[test]
fn an_integration_test_that_calls_the_library_is_selected() {
    let repo = Repo::new(&[
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", "pub fn a() -> u32 { 1 }\npub fn b() {}\n"),
        (
            "tests/it.rs",
            "#[test]\nfn calls_a() { assert_eq!(k::a(), 1); }\n",
        ),
        ("tests/other.rs", "#[test]\nfn calls_b() { k::b(); }\n"),
    ]);
    repo.commit(&[("src/lib.rs", "pub fn a() -> u32 { 2 }\npub fn b() {}\n")]);
    assert_eq!(
        cargo_lines(&repo),
        ["cargo test -p k --test it -- 'calls_a'"]
    );
}

#[test]
fn a_doc_test_of_a_changed_item_is_selected() {
    let lib =
        "/// ```\n/// assert_eq!(k::a(), 1);\n/// ```\npub fn a() -> u32 { 1 }\npub fn b() {}\n";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    repo.commit(&[("src/lib.rs", &lib.replace("{ 1 }", "{ 2 }"))]);
    let lines = cargo_lines(&repo);
    assert!(
        lines.iter().any(|l| l.starts_with("cargo test -p k --doc")),
        "{lines:?}"
    );
}

#[test]
fn a_trait_impl_reaches_the_users_of_its_type() {
    let lib = "
pub struct S;
impl std::fmt::Display for S {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, \"s\") }
}
#[test]
fn shows() { assert_eq!(S.to_string(), \"s\"); }
#[test]
fn unrelated() {}
";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    repo.commit(&[("src/lib.rs", &lib.replace("\"s\")", "\"t\")"))]);
    let out = repo.run(&["tests", "HEAD~1..HEAD"]);
    assert!(out.contains("  shows  "), "{out}");
    assert!(!out.contains("unrelated"), "{out}");
}

#[test]
fn manifests_and_build_scripts_select_whole_packages() {
    let two = "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n";
    let pkg = |n: &str, dep: &str| {
        format!("[package]\nname = \"{n}\"\nedition = \"2021\"\n[dependencies]\n{dep}")
    };
    let (a, b, c) = (
        pkg("a", ""),
        pkg("b", "a = { path = \"../a\" }\n"),
        pkg("c", ""),
    );
    let files = [
        ("Cargo.toml", two),
        ("a/Cargo.toml", a.as_str()),
        (
            "a/src/lib.rs",
            "pub fn x() -> &'static str { include_str!(\"x.txt\") }\n",
        ),
        ("a/src/x.txt", "one"),
        ("a/build.rs", "fn main() {}\n"),
        ("b/Cargo.toml", b.as_str()),
        ("b/src/lib.rs", "pub fn y() {}\n"),
        ("c/Cargo.toml", c.as_str()),
        ("c/src/lib.rs", "pub fn z() {}\n"),
    ];
    for change in [
        ("a/Cargo.toml", format!("{a}\n[features]\nf = []\n")),
        ("a/build.rs", "fn main() { println!(\"x\"); }\n".to_string()),
    ] {
        let repo = Repo::new(&files);
        repo.commit(&[(change.0, &change.1)]);
        let lines = cargo_lines(&repo);
        assert_eq!(
            lines,
            ["cargo test -p a", "cargo test -p b"],
            "{}",
            change.0
        );
    }
    // A workspace manifest that changes the members selects everything.
    let repo = Repo::new(&files);
    repo.commit(&[("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n")]);
    assert_eq!(cargo_lines(&repo), ["cargo test --workspace"]);
}

/// A lockfile of packages `a` (on `dep` of `version`), `b` (on `a`) and `c`.
fn lock(version: &str) -> String {
    let local = |name: &str, deps: &str| {
        format!("[[package]]\nname = \"{name}\"\nversion = \"0.1.0\"\ndependencies = [{deps}]\n\n")
    };
    format!(
        "version = 4\n\n{}{}{}[[package]]\nname = \"dep\"\nversion = \"{version}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
        local("a", "\"dep\""),
        local("b", "\"a\""),
        local("c", ""),
    )
}

#[test]
fn lockfiles_and_workspace_dependencies_select_the_packages_that_use_them() {
    let pkg = |n: &str, dep: &str| {
        format!(
            "[package]\nname = \"{n}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{dep}"
        )
    };
    let root =
        "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n[workspace.dependencies]\ndep = \"1\"\n";
    let (a, b, c) = (
        pkg("a", "dep = { workspace = true }\n"),
        pkg("b", "a = { path = \"../a\" }\n"),
        pkg("c", ""),
    );
    let lock_1 = lock("1.0.0");
    let files = [
        ("Cargo.toml", root),
        ("Cargo.lock", lock_1.as_str()),
        ("a/Cargo.toml", a.as_str()),
        ("a/src/lib.rs", "pub fn x() {}\n"),
        ("b/Cargo.toml", b.as_str()),
        ("b/src/lib.rs", "pub fn y() {}\n"),
        ("c/Cargo.toml", c.as_str()),
        ("c/src/lib.rs", "pub fn z() {}\n"),
    ];
    let a_and_b = ["cargo test -p a", "cargo test -p b"];
    let repo = Repo::new(&files);
    repo.commit(&[("Cargo.lock", &lock("1.0.1"))]);
    assert_eq!(cargo_lines(&repo), a_and_b, "a locked version");
    let repo = Repo::new(&files);
    repo.commit(&[("Cargo.toml", &root.replace("\"1\"", "\"1.0.1\""))]);
    assert_eq!(cargo_lines(&repo), a_and_b, "a workspace dependency");
    // Keys that only describe a package select nothing.
    let repo = Repo::new(&files);
    let described = c.replace("edition", "description = \"z\"\nedition");
    repo.commit(&[("c/Cargo.toml", &described)]);
    assert_eq!(cargo_lines(&repo), Vec::<String>::new(), "a description");
}

#[test]
fn a_macro_that_declares_tests_is_selected_by_its_module() {
    let lib = "
macro_rules! cases { ($($n:ident),*) => { $( #[test] fn $n() { assert!(super::a() > 0); } )* } }
pub fn a() -> u32 { 1 }
#[cfg(test)]
mod tests { cases!(one, two); }
";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    repo.commit(&[("src/lib.rs", &lib.replace("{ 1 }", "{ 2 }"))]);
    let lines = cargo_lines(&repo);
    assert!(lines.iter().any(|l| l.contains("'tests::'")), "{lines:?}");
}

#[test]
fn the_working_tree_is_compared_without_changing_the_index() {
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", LIB)]);
    repo.write(&[("src/lib.rs", &LIB.replace("{ 2 }", "{ 3 }"))]);
    let status = repo.git(&["status", "--porcelain"]);
    let out = repo.run(&["tests", "HEAD"]);
    assert!(out.contains("tests::uses_b"), "{out}");
    assert!(!out.contains("uses_a"), "{out}");
    assert_eq!(repo.git(&["status", "--porcelain"]), status);
}

#[test]
fn json_has_the_filters() {
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", LIB)]);
    repo.commit(&[("src/lib.rs", &LIB.replace("{ 1 }", "{ 1 + 0 }"))]);
    let out = repo.run(&["--format", "json", "tests", "HEAD~1..HEAD"]);
    assert!(out.contains("\"nextest\":\"(package(=k) & (kind(=lib) | kind(=proc-macro)) & (test(=tests::uses_a) | test(/^tests::uses_a::/)))\""), "{out}");
}

/// The filters of the `cargo test --doc` commands that `tests` prints.
fn doc_filters(repo: &Repo) -> Vec<String> {
    let lines = cargo_lines(repo);
    let doc = lines
        .iter()
        .find(|l| l.contains(" --doc"))
        .expect("a doc command");
    let filters = doc.split(" -- ").nth(1).unwrap_or("");
    filters
        .split_whitespace()
        .map(|f| f.trim_matches('\'').to_string())
        .collect()
}

#[test]
fn doc_test_filters_match_the_names_that_rustdoc_gives() {
    // rustdoc names a documentation test `<file> - <item path> (line <n>)`, and `cargo test`
    // runs the tests whose name contains a filter.
    let lib = "
/// ```
/// k::a();
/// ```
pub fn a() -> u32 { 1 }
pub mod m {
    /// ```
    /// k::a();
    /// ```
    pub struct S;
}
";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    repo.commit(&[("src/lib.rs", &lib.replace("{ 1 }", "{ 2 }"))]);
    let names = ["src/lib.rs - a (line 2)", "src/lib.rs - m::S (line 7)"];
    let filters = doc_filters(&repo);
    for name in names {
        assert!(
            filters.iter().any(|f| name.contains(f.as_str())),
            "{name}: {filters:?}"
        );
    }
}

#[test]
fn packages_outside_the_root_workspace_are_not_selected() {
    let fuzz = "[package]\nname = \"fuzz\"\nedition = \"2021\"\n[workspace]\nmembers = [\".\"]\n";
    let files = [
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nedition = \"2021\"\n",
        ),
        ("a/src/lib.rs", "pub fn x() {}\n"),
        ("fuzz/Cargo.toml", fuzz),
        (
            "fuzz/src/lib.rs",
            "pub fn y() {}\n#[test]\nfn t() { y() }\n",
        ),
    ];
    let repo = Repo::new(&files);
    repo.commit(&[
        ("fuzz/Cargo.toml", &format!("{fuzz}[features]\nf = []\n")),
        (
            "fuzz/src/lib.rs",
            "pub fn y() { let _ = 1; }\n#[test]\nfn t() { y() }\n",
        ),
    ]);
    let lines = cargo_lines(&repo);
    assert!(lines.iter().all(|l| !l.contains("fuzz")), "{lines:?}");
}

#[test]
fn files_that_no_code_names_select_nothing() {
    let lib = "pub fn x() -> &'static str { include_str!(\"../data/used.txt\") }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { super::x(); }\n}\n";
    let files = [
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", lib),
        ("data/used.txt", "a"),
        ("AGENTS.md", "a"),
        (".github/workflows/ci.yml", "a"),
        (".env", "a"),
    ];
    for (path, want) in [
        ("AGENTS.md", vec![]),
        (".github/workflows/ci.yml", vec![]),
        ("data/used.txt", vec!["cargo test -p k --lib -- 'tests::t'"]),
        (".env", vec!["cargo test -p k"]),
    ] {
        let repo = Repo::new(&files);
        repo.commit(&[(path, "b")]);
        assert_eq!(cargo_lines(&repo), want, "{path}");
    }
}

#[test]
fn a_name_reaches_only_crates_that_can_see_the_item() {
    let pkg = |n: &str, deps: &str| {
        format!("[package]\nname = \"{n}\"\nedition = \"2021\"\n[dependencies]\n{deps}")
    };
    let (a, b, c) = (
        pkg("a", ""),
        pkg("b", ""),
        pkg("c", "a = { path = \"../a\" }\n"),
    );
    let user = "pub fn go(x: &dyn std::any::Any) -> bool { x.is::<u8>() && x.helper() }\n#[test]\nfn t() { go(&1u8); }\n";
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n",
        ),
        ("a/Cargo.toml", a.as_str()),
        ("a/src/lib.rs", "pub fn helper() -> bool { true }\n"),
        ("b/Cargo.toml", b.as_str()),
        ("b/src/lib.rs", user),
        ("c/Cargo.toml", c.as_str()),
        ("c/src/lib.rs", user),
    ];
    let repo = Repo::new(&files);
    repo.commit(&[("a/src/lib.rs", "pub fn helper() -> bool { false }\n")]);
    let out = repo.run(&["tests", "HEAD~1..HEAD"]);
    assert!(out.contains("cargo test -p c"), "{out}");
    assert!(!out.contains("cargo test -p b"), "{out}");
}

#[test]
fn a_package_with_an_empty_workspace_table_is_not_a_member() {
    let guest = "[workspace]\n\n[package]\nname = \"guest\"\nedition = \"2021\"\n";
    let files = [
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nedition = \"2021\"\n",
        ),
        ("a/src/lib.rs", "pub fn x() {}\n"),
        ("bin/guest/Cargo.toml", guest),
        (
            "bin/guest/src/main.rs",
            "fn main() {}\n#[test]\nfn t() {}\n",
        ),
    ];
    let repo = Repo::new(&files);
    repo.commit(&[(
        "bin/guest/Cargo.toml",
        &format!("{guest}[features]\nf = []\n"),
    )]);
    let lines = cargo_lines(&repo);
    assert!(lines.iter().all(|l| !l.contains("guest")), "{lines:?}");
}

#[test]
fn a_test_attribute_macro_may_add_tests_to_its_module() {
    let lib = "
pub fn a() -> u32 { 1 }
#[cfg(test)]
mod tests {
    #[crate::test]
    fn uses_a() { assert_eq!(super::a(), 1); }
    #[tokio::test]
    async fn plain() { assert_eq!(super::a(), 1); }
}
";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    repo.commit(&[("src/lib.rs", &lib.replace("{ 1 }", "{ 2 }"))]);
    let lines = cargo_lines(&repo);
    // `#[crate::test]` may emit `uses_a_with_nest_service` next to `uses_a`.
    assert!(lines.iter().any(|l| l.contains("'tests::'")), "{lines:?}");
}

#[test]
fn a_same_size_edit_in_the_second_of_the_index_is_seen() {
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", LIB)]);
    let file = repo.dir.path().join("src/lib.rs");
    let index = repo.dir.path().join(".git/index");
    // git compares whole seconds. An edit in the second of the checkout before it, with
    // the same size, is told only by the index's own time, which is in that second too.
    let then = fs::metadata(&file).unwrap().modified().unwrap();
    repo.write(&[("src/lib.rs", &LIB.replace("{ 2 }", "{ 3 }"))]);
    for path in [&index, &file] {
        let f = fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(then).unwrap();
    }
    // The command runs in a later second.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let out = repo.run(&["tests", "HEAD"]);
    assert!(out.contains("tests::uses_b"), "{out}");
}

#[test]
fn a_doc_test_from_an_included_file_is_selected_with_its_item() {
    let lib = "#[doc = include_str!(\"../docs/a.md\")]\npub fn a() -> u32 { 1 }\n\n/// ```\n/// assert_eq!(k::b(), 2);\n/// ```\npub fn b() -> u32 { 2 }\n";
    let doc = "Adds one.\n\n```\nassert_eq!(k::a(), 1);\n```\n";
    let files = [
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", lib),
        ("docs/a.md", doc),
    ];
    // The item's body changes: the doc test calls it.
    let repo = Repo::new(&files);
    repo.commit(&[("src/lib.rs", &lib.replace("{ 1 }", "{ 1 + 0 }"))]);
    assert_eq!(cargo_lines(&repo), ["cargo test -p k --doc -- 'a'"]);
}

#[test]
fn a_changed_file_selects_the_units_whose_strings_name_it() {
    let lib = "
pub fn a() -> u32 { 1 }
#[cfg(test)]
mod tests {
    #[test]
    fn reads() { assert!(!include_str!(\"../data/x.txt\").is_empty()); }
    #[test]
    fn other() { assert_eq!(super::a(), 1); }
}
";
    let workspace = "[workspace]\nmembers = [\"k\"]\n";
    let files = [
        ("Cargo.toml", workspace),
        ("k/Cargo.toml", MANIFEST),
        ("k/src/lib.rs", lib),
        ("k/data/x.txt", "a"),
        ("k/CHANGELOG.md", "a"),
    ];
    // The directory of the package, `k`, is in every file; only the file's name counts.
    for (path, want) in [
        (
            "k/data/x.txt",
            vec!["cargo test -p k --lib -- 'tests::reads'"],
        ),
        ("k/CHANGELOG.md", vec![]),
    ] {
        let repo = Repo::new(&files);
        repo.commit(&[(path, "b")]);
        assert_eq!(cargo_lines(&repo), want, "{path}");
    }
}

#[test]
fn a_file_in_no_crate_selects_the_tests_that_name_it() {
    let lib = "pub fn a() -> u32 { 1 }\npub fn b() -> u32 { 2 }\n#[test]\nfn uses_b() { assert_eq!(b(), 2); }\n";
    let ui = "#[test]\nfn ui() { let _ = \"tests/ui/*.rs\"; }\n";
    let case = "fn main() { assert_eq!(k::a(), 1); }\n";
    let files = [
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", lib),
        ("tests/ui.rs", ui),
        ("tests/ui/case.rs", case),
    ];
    // A change that the compile-test case uses selects the test that compiles it.
    let repo = Repo::new(&files);
    repo.commit(&[("src/lib.rs", &lib.replace("{ 1 }", "{ 3 }"))]);
    assert_eq!(cargo_lines(&repo), ["cargo test -p k --test ui -- 'ui'"]);
    // So does a change of the case.
    let repo = Repo::new(&files);
    repo.commit(&[("tests/ui/case.rs", "fn main() {}\n")]);
    assert_eq!(cargo_lines(&repo), ["cargo test -p k --test ui -- 'ui'"]);
}

#[test]
fn inner_documentation_selects_the_doc_tests_of_its_module_only() {
    let lib = "//! Adds.\n//!\n//! ```\n//! assert_eq!(k::a(), 1);\n//! ```\n\npub fn a() -> u32 { 1 }\n\n#[test]\nfn t() { assert_eq!(a(), 1); }\n";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    repo.commit(&[("src/lib.rs", &lib.replace("Adds.", "Adds one."))]);
    let lines = cargo_lines(&repo);
    assert!(lines.iter().all(|l| l.contains("--doc")), "{lines:?}");
    assert!(!lines.is_empty(), "{lines:?}");
    // `#![doc(..)]` may change how every doc test runs.
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    let attr = format!("#![doc(test(attr(deny(warnings))))]\n{lib}");
    repo.commit(&[("src/lib.rs", &attr)]);
    assert_eq!(cargo_lines(&repo), ["cargo test -p k"]);
}

#[test]
fn a_macro_imported_under_another_name_is_the_macro_it_names() {
    let lib = "
macro_rules! mk { ($n:ident, $f:ident) => { pub fn $n() -> u32 { $f() } } }
pub(crate) use mk as make;
pub fn a() -> u32 { 1 }
pub fn b() -> u32 { 2 }
make!(x, a);
#[cfg(test)]
mod tests {
    #[test]
    fn uses_x() { assert_eq!(super::x(), 1); }
    #[test]
    fn uses_b() { assert_eq!(super::b(), 2); }
}
";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    repo.commit(&[("src/lib.rs", &lib.replace("{ 1 }", "{ 3 }"))]);
    assert_eq!(
        cargo_lines(&repo),
        ["cargo test -p k --lib -- 'tests::uses_x'"]
    );
}

#[test]
fn a_foreign_macro_in_an_impl_declares_no_test() {
    let lib = "
pub struct S;
pub fn a() -> u32 { 1 }
impl S { forward! { a } }
pub fn b() -> u32 { 2 }
#[cfg(test)]
mod tests {
    #[test]
    fn uses_s() { let _ = super::S; }
    #[test]
    fn uses_b() { assert_eq!(super::b(), 2); }
}
";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    repo.commit(&[("src/lib.rs", &lib.replace("{ 1 }", "{ 3 }"))]);
    assert_eq!(
        cargo_lines(&repo),
        ["cargo test -p k --lib -- 'tests::uses_s'"]
    );
}

#[test]
fn a_procedural_macro_names_other_crates_only_where_it_is_called() {
    let pkg =
        |n: &str, rest: &str| format!("[package]\nname = \"{n}\"\nedition = \"2021\"\n{rest}");
    let m = pkg("m", "[lib]\nproc-macro = true\n");
    let v = pkg("v", "[dependencies]\nm = { path = \"../m\" }\n");
    let (a, u, w) = (
        pkg("a", ""),
        pkg(
            "u",
            "[dependencies]\na = { path = \"../a\" }\nm = { path = \"../m\" }\n",
        ),
        pkg(
            "w",
            "[dependencies]\na = { path = \"../a\" }\nm = { path = \"../m\" }\n",
        ),
    );
    let macro_lib = "
extern crate proc_macro;
use proc_macro::TokenStream;
#[proc_macro_derive(Helper)]
pub fn helper(_: TokenStream) -> TokenStream {
    quote::quote! { impl Thing { pub fn go() -> u32 { ::a::helper() } } }.into()
}
";
    let user = "#[derive(m::Helper)]\npub struct Thing;\n#[test]\nfn derived() { assert_eq!(Thing::go(), 1); }\n";
    let other = "#[test]\nfn plain() { assert_eq!(1, 1); }\n";
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"m\", \"u\", \"v\", \"w\"]\n",
        ),
        ("a/Cargo.toml", a.as_str()),
        ("a/src/lib.rs", "pub fn helper() -> u32 { 1 }\n"),
        ("m/Cargo.toml", m.as_str()),
        ("m/src/lib.rs", macro_lib),
        ("u/Cargo.toml", u.as_str()),
        ("u/src/lib.rs", user),
        // `v` calls the macro but cannot see `a`: the code written there names no item of it.
        ("v/Cargo.toml", v.as_str()),
        ("v/src/lib.rs", user),
        ("w/Cargo.toml", w.as_str()),
        ("w/src/lib.rs", other),
    ];
    let repo = Repo::new(&files);
    repo.commit(&[("a/src/lib.rs", "pub fn helper() -> u32 { 2 }\n")]);
    assert_eq!(cargo_lines(&repo), ["cargo test -p u --lib -- 'derived'"]);
    // A change of the macro itself may change any code that calls it.
    let repo = Repo::new(&files);
    repo.commit(&[("m/src/lib.rs", &macro_lib.replace("go()", "run()"))]);
    let lines = cargo_lines(&repo);
    assert!(lines.contains(&"cargo test -p u".to_string()), "{lines:?}");
}

#[test]
fn a_macro_names_items_only_in_the_crates_that_can_call_it() {
    let pkg = |n: &str, deps: &str| {
        format!("[package]\nname = \"{n}\"\nedition = \"2021\"\n[dependencies]\n{deps}")
    };
    let (a, b, c) = (
        pkg("a", ""),
        pkg("b", ""),
        pkg("c", "a = { path = \"../a\" }\nb = { path = \"../b\" }\n"),
    );
    // `a` cannot see `b`: its own macro names no item of `b`. Its exported macro expands
    // in `c`, which can.
    let a_lib = "
#[macro_export]
macro_rules! call { () => { helper() } }
#[cfg(test)]
mod tests {
    macro_rules! local { () => { helper() } }
    fn helper() -> u32 { 1 }
    #[test]
    fn t() { assert_eq!(local!(), 1); }
}
";
    let c_lib = "use b::helper;\n#[test]\nfn exported() { assert_eq!(a::call!(), 1); }\n";
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n",
        ),
        ("a/Cargo.toml", a.as_str()),
        ("a/src/lib.rs", a_lib),
        ("b/Cargo.toml", b.as_str()),
        ("b/src/lib.rs", "pub fn helper() -> u32 { 1 }\n"),
        ("c/Cargo.toml", c.as_str()),
        ("c/src/lib.rs", c_lib),
    ];
    let repo = Repo::new(&files);
    repo.commit(&[("b/src/lib.rs", "pub fn helper() -> u32 { 2 }\n")]);
    assert_eq!(cargo_lines(&repo), ["cargo test -p c --lib -- 'exported'"]);
}

#[test]
fn the_census_counts_the_tests_selected_by_name() {
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", LIB)]);
    repo.commit(&[("src/lib.rs", &LIB.replace("{ 1 }", "{ 1 + 0 }"))]);
    let out = repo.run(&["--format", "json", "tests", "HEAD~1..HEAD"]);
    assert!(
        out.contains("\"tests_known\":2,\"tests_selected\":1,"),
        "{out}"
    );
    assert!(out.contains("\"why\":{\"exact\":1}"), "{out}");
}

#[test]
fn a_changed_function_that_an_import_also_seeds_stays_certain() {
    // `f` changes, and so does the import of a name it uses: it is changed, not only
    // possibly reached through the import.
    let lib = "
mod x { pub fn helper() -> u32 { 1 } }
mod y { pub fn helper() -> u32 { 1 } }
use x::helper;
pub fn f() -> u32 { helper() }

#[cfg(test)]
mod tests {
    #[test]
    fn uses_f() { assert_eq!(super::f(), 1); }
}
";
    let repo = Repo::new(&[("Cargo.toml", MANIFEST), ("src/lib.rs", lib)]);
    let changed = lib
        .replace("use x::helper;", "use y::helper;")
        .replace("{ helper() }", "{ helper() + 0 }");
    repo.commit(&[("src/lib.rs", &changed)]);
    let out = repo.run(&["tests", "HEAD~1..HEAD"]);
    assert!(out.contains("certain   tests::uses_f"), "{out}");
}
