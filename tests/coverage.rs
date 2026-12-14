//! `coverage import`: line coverage stored by blob, and the coverage of items in `coverage`,
//! `context` and `tests`.

use std::{fs, path::Path, process::Command};

use tempfile::TempDir;

const LIB: &str = "pub fn a(x: u32) -> u32 {
    if x > 1 {
        return 2;
    }
    x
}

pub fn b() -> u32 {
    7
}

#[test]
fn t_a() {
    assert_eq!(a(0), 0);
}
";

/// lcov of `LIB`: `a` runs but not its branch, `b` never runs.
const LCOV: &str = "TN:\nSF:{root}/src/lib.rs\nDA:1,1\nDA:2,1\nDA:3,0\nDA:5,1\nDA:6,1\nDA:8,0\nDA:9,0\nDA:10,0\nend_of_record\n";

/// The lines that the test `t_a` runs.
const LCOV_T_A: &str = "SF:src/lib.rs\nDA:1,1\nDA:2,1\nDA:5,1\nDA:8,0\nend_of_record\n";

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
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
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run(dir: &Path, store: &Path, args: &[&str]) -> String {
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

fn repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    fs::write(
        d.join("Cargo.toml"),
        "[package]\nname = \"k\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::create_dir_all(d.join("src")).unwrap();
    fs::write(d.join("src/lib.rs"), LIB).unwrap();
    git(d, &["add", "-A"]);
    git(d, &["commit", "-q", "-m", "one"]);
    dir
}

#[test]
fn items_get_the_lines_of_their_span() {
    let repo = repo();
    let store = TempDir::new().unwrap();
    let root = repo.path().canonicalize().unwrap();
    let reports = TempDir::new().unwrap();
    let lcov = reports.path().join("lcov.info");
    fs::write(&lcov, LCOV.replace("{root}", &root.display().to_string())).unwrap();
    let t_a = reports.path().join("t_a.info");
    fs::write(&t_a, LCOV_T_A).unwrap();
    let lcov = lcov.to_str().unwrap();
    let out = run(
        repo.path(),
        store.path(),
        &["coverage", "import", "HEAD", lcov],
    );
    assert_eq!(out, "imported 1 files (1 blobs) at HEAD\n");
    run(
        repo.path(),
        store.path(),
        &[
            "coverage",
            "import",
            "HEAD",
            t_a.to_str().unwrap(),
            "--test",
            "k$t_a",
        ],
    );
    let out = run(
        repo.path(),
        store.path(),
        &["coverage", "HEAD", "src/lib.rs"],
    );
    let lines: Vec<&str> = out.lines().skip(1).collect();
    assert_eq!(
        lines,
        [
            "fn a  line 1  4/5 lines  partly covered  tests: k$t_a",
            "fn b  line 8  0/3 lines  uncovered",
            "fn t_a  line 13  0/0 lines  not instrumented",
        ]
    );
    // An unrelated commit keeps the coverage: the blob is the same.
    fs::write(repo.path().join("README"), "x").unwrap();
    git(repo.path(), &["add", "-A"]);
    git(repo.path(), &["commit", "-q", "-m", "readme"]);
    let context = run(
        repo.path(),
        store.path(),
        &["context", "HEAD", "a", "--part", "tests"],
    );
    assert!(
        context.contains("## coverage\n  4 of 5 instrumented lines run; run by k$t_a\n"),
        "{context}"
    );
    // A change of `a` shows its old coverage under `tests`.
    fs::write(
        repo.path().join("src/lib.rs"),
        LIB.replace("return 2;", "return 3;"),
    )
    .unwrap();
    git(repo.path(), &["commit", "-q", "-a", "-m", "edit"]);
    let tests = run(repo.path(), store.path(), &["tests", "HEAD~1..HEAD"]);
    assert!(
        tests.contains("coverage of the changed items at the old revision:\n  covered  a  src/lib.rs:1  4 of 5 lines; run by k$t_a\n"),
        "{tests}"
    );
    // The changed file has no coverage now.
    let out = run(
        repo.path(),
        store.path(),
        &["coverage", "HEAD", "src/lib.rs"],
    );
    assert!(out.contains("no coverage imported for this blob"), "{out}");
}

/// Two methods named `a`, each run by one test through a receiver of unknown type: both tests
/// reach both methods by name, so each pick is possible. `T` is in a file of its own.
const SUITE_LIB: &str = "mod t;
pub use t::*;
pub struct S;
impl S {
    pub fn a(&self) -> u32 {
        1
    }
}
pub fn make() -> S {
    S
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calls_s() {
        let s = std::hint::black_box(make());
        assert_eq!(s.a(), 1);
    }
    #[test]
    fn calls_t() {
        let t = std::hint::black_box(make_t());
        assert_eq!(t.a(), 3);
    }
}
";

const SUITE_T: &str = "pub struct T;
impl T {
    pub fn a(&self) -> u32 {
        3
    }
}
pub fn make_t() -> T {
    T
}
";

/// Lines of files, as `(path, first, last)`.
type Spans = &'static [(&'static str, u32, u32)];

/// The instrumented lines.
const INSTRUMENTED: Spans = &[
    ("src/lib.rs", 5, 7),
    ("src/lib.rs", 9, 11),
    ("src/lib.rs", 17, 20),
    ("src/lib.rs", 22, 25),
    ("src/t.rs", 3, 5),
    ("src/t.rs", 7, 9),
];

/// The lines that each test runs.
const CALLS_S: Spans = &[
    ("src/lib.rs", 5, 7),
    ("src/lib.rs", 9, 11),
    ("src/lib.rs", 17, 20),
];
const CALLS_T: Spans = &[
    ("src/lib.rs", 22, 25),
    ("src/t.rs", 3, 5),
    ("src/t.rs", 7, 9),
];

/// A repository with one commit of the suite crate, and a store.
struct Suite {
    repo: TempDir,
    store: TempDir,
    reports: TempDir,
}

impl Suite {
    fn new() -> Suite {
        let s = Suite {
            repo: TempDir::new().unwrap(),
            store: TempDir::new().unwrap(),
            reports: TempDir::new().unwrap(),
        };
        git(s.repo.path(), &["init", "-q", "-b", "main"]);
        s.commit(&[
            (
                "Cargo.toml",
                "[package]\nname = \"k\"\nedition = \"2021\"\n",
            ),
            ("src/lib.rs", SUITE_LIB),
            ("src/t.rs", SUITE_T),
        ]);
        s
    }

    fn commit(&self, files: &[(&str, &str)]) {
        for (path, text) in files {
            fs::write(self.repo.path().join(path), text).unwrap_or_else(|_| {
                fs::create_dir_all(self.repo.path().join(path).parent().unwrap()).unwrap();
                fs::write(self.repo.path().join(path), text).unwrap()
            });
        }
        git(self.repo.path(), &["add", "-A"]);
        git(
            self.repo.path(),
            &["commit", "-q", "--allow-empty", "-m", "c"],
        );
    }

    fn run(&self, args: &[&str]) -> String {
        run(self.repo.path(), self.store.path(), args)
    }

    /// Imports `tests`, each with the lines it runs, as the suite at `rev`.
    fn import(&self, rev: &str, tests: &[(&str, Spans)]) -> String {
        let mut list = String::new();
        for (k, (name, ran)) in tests.iter().enumerate() {
            let mut lcov = String::new();
            for path in ["src/lib.rs", "src/t.rs"] {
                lcov.push_str(&format!("SF:{path}\n"));
                let spans = INSTRUMENTED.iter().filter(|s| s.0 == path);
                for line in spans.flat_map(|s| s.1..=s.2) {
                    let hit = ran
                        .iter()
                        .any(|r| r.0 == path && r.1 <= line && line <= r.2);
                    lcov.push_str(&format!("DA:{line},{}\n", u32::from(hit)));
                }
                lcov.push_str("end_of_record\n");
            }
            let report = self.reports.path().join(format!("{rev}-{k}.info"));
            fs::write(&report, lcov).unwrap();
            list.push_str(&format!("{name}\t{}\n", report.display()));
        }
        let path = self.reports.path().join(format!("{rev}.tsv"));
        fs::write(&path, list).unwrap();
        self.run(&["coverage", "import", rev, "--suite", path.to_str().unwrap()])
    }

    fn import_both(&self, rev: &str) {
        self.import(
            rev,
            &[("k$tests::calls_s", CALLS_S), ("k$tests::calls_t", CALLS_T)],
        );
    }
}

/// The `kept` and `dropped` lines of `tests --coverage`.
fn verdicts(out: &str) -> Vec<&str> {
    out.lines()
        .filter(|l| l.starts_with("  kept ") || l.starts_with("  dropped "))
        .map(str::trim)
        .collect()
}

#[test]
fn a_test_that_ran_none_of_the_changed_functions_is_dropped() {
    let s = Suite::new();
    let out = s.import(
        "HEAD",
        &[("k$tests::calls_s", CALLS_S), ("k$tests::calls_t", CALLS_T)],
    );
    assert_eq!(
        out,
        "imported 2 tests at HEAD: 2 blobs, 3 test rows, 78 bytes stored from 408 bytes of reports\n"
    );
    s.commit(&[(
        "src/lib.rs",
        &SUITE_LIB.replace("        1\n", "        1 + 0\n"),
    )]);
    let out = s.run(&["tests", "HEAD~1..HEAD", "--coverage", "HEAD~1"]);
    assert!(out.contains("(0 certain, 2 possible)"), "{out}");
    assert!(out.contains("  checked    src/lib.rs: S::a\n"), "{out}");
    assert_eq!(
        verdicts(&out),
        [
            "kept     k$tests::calls_s: ran src/lib.rs: S::a",
            "dropped  k$tests::calls_t: ran none of the changed functions",
        ]
    );
    // A pick of one dropped test keeps only the tests under its name, so the filter does
    // not grow with the dropped tests: one `-E` argument holds at most 128 KiB on Linux.
    assert!(
        out.contains("(kind(=lib) | kind(=proc-macro)) & test(/^tests::calls_t::/))"),
        "{out}"
    );
    assert!(!out.contains("!(test(=tests::calls_t))"), "{out}");
    assert!(
        out.ends_with("  cargo test -p k --lib -- 'tests::calls_s'\n"),
        "{out}"
    );
    let json = s.run(&[
        "--format",
        "json",
        "tests",
        "HEAD~1..HEAD",
        "--coverage",
        "HEAD~1",
    ]);
    assert!(json.contains("\"name\":\"tests::calls_t\",\"certain\":false,\"place\":\"src/lib.rs:22\",\"reason\":\"k::tests::calls_t -> k::S::a\",\"dropped\":[\"tests::calls_t\"]}"), "{json}");
    assert!(
        json.contains(
            "\"coverage\":{\"rev\":\"HEAD~1\",\"suite_tests\":2,\"selected\":2,\"dropped\":1,"
        ),
        "{json}"
    );
    // Without --coverage nothing changes.
    let plain = s.run(&["tests", "HEAD~1..HEAD"]);
    assert!(!plain.contains("dropped"), "{plain}");
    assert!(
        plain.contains("'tests::calls_s' 'tests::calls_t'"),
        "{plain}"
    );
}

#[test]
fn a_test_that_a_change_coverage_cannot_rule_out_reaches_is_kept() {
    // A signature: code that does not run it can change with it.
    let s = Suite::new();
    s.import_both("HEAD");
    let lib = SUITE_LIB.replace("a(&self) -> u32 {", "a(&self) -> u32 where Self: Sized {");
    s.commit(&[("src/lib.rs", &lib)]);
    let out = s.run(&["tests", "HEAD~1..HEAD", "--coverage", "HEAD~1"]);
    assert_eq!(
        verdicts(&out),
        [
            "kept     k$tests::calls_s: a change that coverage cannot rule out reaches it",
            "kept     k$tests::calls_t: a change that coverage cannot rule out reaches it",
        ]
    );
}

#[test]
fn bodies_that_act_without_running_are_not_ruled_out() {
    let cases = [
        // A `const fn` runs at compile time too.
        SUITE_LIB.replace(
            "pub fn a(&self) -> u32 {\n        1",
            "pub const fn a(&self) -> u32 {\n        2",
        ),
        // An impl in a body is seen by all code.
        SUITE_LIB.replace(
            "        1\n",
            "        struct L;\n        impl L {}\n        1\n",
        ),
    ];
    let attr = SUITE_LIB.replace(
        "    pub fn a(&self)",
        "    #[some_macro]\n    pub fn a(&self)",
    );
    for (k, lib) in cases.iter().enumerate() {
        let s = Suite::new();
        if k == 0 {
            let before = SUITE_LIB.replace(
                "pub fn a(&self) -> u32 {\n        1",
                "pub const fn a(&self) -> u32 {\n        1",
            );
            s.commit(&[("src/lib.rs", &before)]);
        }
        s.import_both("HEAD");
        s.commit(&[("src/lib.rs", lib)]);
        let out = s.run(&["tests", "HEAD~1..HEAD", "--coverage", "HEAD~1"]);
        assert!(!out.contains("dropped  "), "{k}: {out}");
        assert!(!out.contains("checked "), "{k}: {out}");
    }
    // An attribute macro may write anything from the body.
    let s = Suite::new();
    s.commit(&[("src/lib.rs", &attr)]);
    s.import_both("HEAD");
    s.commit(&[(
        "src/lib.rs",
        &attr.replace("        1\n", "        1 + 0\n"),
    )]);
    let out = s.run(&["tests", "HEAD~1..HEAD", "--coverage", "HEAD~1"]);
    assert!(!out.contains("dropped  "), "{out}");
}

#[test]
fn coverage_of_another_blob_of_a_changed_file_is_not_trusted() {
    let s = Suite::new();
    s.import_both("HEAD");
    // The file changes after the coverage, then the change.
    let lib = SUITE_LIB.replace("    S\n}", "    S {}\n}");
    s.commit(&[("src/lib.rs", &lib)]);
    s.commit(&[("src/lib.rs", &lib.replace("        1\n", "        1 + 0\n"))]);
    let out = s.run(&["tests", "HEAD~1..HEAD", "--coverage", "HEAD~2"]);
    assert!(
        out.contains("  unchecked  src/lib.rs: S::a: no coverage of this blob of the file\n"),
        "{out}"
    );
    assert!(!out.contains("dropped  "), "{out}");
}

#[test]
fn changes_since_the_coverage_revision_keep_the_tests_they_reach() {
    // `T::a` changes after the coverage: `calls_t` ran it, so it may run other code now.
    let s = Suite::new();
    s.import_both("HEAD");
    s.commit(&[(
        "src/t.rs",
        &SUITE_T.replace("        3\n", "        3 + 0\n"),
    )]);
    s.commit(&[(
        "src/lib.rs",
        &SUITE_LIB.replace("        1\n", "        1 + 0\n"),
    )]);
    let out = s.run(&["tests", "HEAD~1..HEAD", "--coverage", "HEAD~2"]);
    assert!(out.contains("  checked    src/lib.rs: S::a\n"), "{out}");
    assert!(
        out.contains("  checked    src/t.rs: T::a (since the coverage revision)\n"),
        "{out}"
    );
    assert_eq!(
        verdicts(&out),
        [
            "kept     k$tests::calls_s: ran src/lib.rs: S::a",
            "kept     k$tests::calls_t: since the coverage revision: ran src/t.rs: T::a",
        ]
    );
    // A change since then that coverage cannot rule out keeps every test it reaches.
    let s = Suite::new();
    s.import_both("HEAD");
    s.commit(&[(
        "src/t.rs",
        &SUITE_T.replace("    pub fn a", "    #[inline]\n    pub fn a"),
    )]);
    s.commit(&[(
        "src/lib.rs",
        &SUITE_LIB.replace("        1\n", "        1 + 0\n"),
    )]);
    let out = s.run(&["tests", "HEAD~1..HEAD", "--coverage", "HEAD~2"]);
    assert!(
        out.contains("kept     k$tests::calls_t: since the coverage revision: a change that coverage cannot rule out reaches it"),
        "{out}"
    );
}

#[test]
fn a_test_that_the_suite_does_not_have_stays_selected() {
    let s = Suite::new();
    s.import("HEAD", &[("k$tests::calls_s", CALLS_S)]);
    s.commit(&[(
        "src/lib.rs",
        &SUITE_LIB.replace("        1\n", "        1 + 0\n"),
    )]);
    let out = s.run(&["tests", "HEAD~1..HEAD", "--coverage", "HEAD~1"]);
    assert_eq!(
        verdicts(&out),
        ["kept     k$tests::calls_s: ran src/lib.rs: S::a"]
    );
    assert!(out.contains("'tests::calls_s' 'tests::calls_t'"), "{out}");
    assert!(!out.contains("!("), "{out}");
}

#[test]
fn a_report_of_other_content_is_not_stored() {
    let s = Suite::new();
    let list = s.reports.path().join("list");
    let report = s.reports.path().join("t.info");
    fs::write(&report, "SF:src/t.rs\nDA:3,1\nDA:40,1\nend_of_record\n").unwrap();
    fs::write(&list, format!("k$tests::calls_t\t{}\n", report.display())).unwrap();
    let out = s.run(&[
        "coverage",
        "import",
        "HEAD",
        "--suite",
        list.to_str().unwrap(),
    ]);
    assert!(out.contains("0 blobs"), "{out}");
    assert!(
        out.contains("report lines past the end of the file: src/t.rs"),
        "{out}"
    );
}

#[test]
fn a_body_that_calls_a_macro_that_may_implement_a_trait_is_not_ruled_out() {
    // A macro in a body can declare an impl that all code sees: one of another crate, or one
    // of the repository with `impl` in its tokens. The definition stays on line 2.
    let local = "pub use t::*; macro_rules! imp { ($t:ident) => { impl Clone for $t { fn clone(&self) -> Self { $t } } }; }\n";
    for (line, body) in [
        ("pub use t::*;\n", "other::declare!(S);"),
        (local, "imp!(S);"),
    ] {
        let s = Suite::new();
        let lib = SUITE_LIB.replace("pub use t::*;\n", line);
        s.commit(&[("src/lib.rs", &lib)]);
        s.import_both("HEAD");
        let changed = lib.replace("        1\n", &format!("        {body} 1\n"));
        s.commit(&[("src/lib.rs", &changed)]);
        let out = s.run(&["tests", "HEAD~1..HEAD", "--coverage", "HEAD~1"]);
        assert!(!out.contains("dropped  "), "{body}: {out}");
    }
}

#[test]
fn a_suite_maps_only_the_files_of_the_repository() {
    // A file of the same name elsewhere, as a dependency's, is not the repository's.
    let s = Suite::new();
    let list = s.reports.path().join("list");
    let report = s.reports.path().join("t.info");
    let lcov = "SF:/elsewhere/dep/src/t.rs\nDA:3,0\nDA:4,0\nend_of_record\n";
    fs::write(&report, lcov).unwrap();
    fs::write(&list, format!("k$tests::calls_t\t{}\n", report.display())).unwrap();
    let out = s.run(&[
        "coverage",
        "import",
        "HEAD",
        "--suite",
        list.to_str().unwrap(),
    ]);
    assert!(out.contains(": 0 blobs, 0 test rows"), "{out}");
}
