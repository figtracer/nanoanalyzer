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
    // A workspace manifest or the lockfile selects everything.
    let repo = Repo::new(&files);
    repo.commit(&[("Cargo.lock", "# x\n")]);
    assert_eq!(cargo_lines(&repo), ["cargo test --workspace"]);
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
