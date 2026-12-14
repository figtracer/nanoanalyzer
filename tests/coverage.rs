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
    let context = run(repo.path(), store.path(), &["context", "HEAD", "a"]);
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
