//! How nanoanalyzer reads git: partial clones, a dying `git cat-file`, odd trees and
//! revisions. Each test runs the CLI against throwaway repositories and a private store.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use tempfile::TempDir;

/// Writes an executable shell script.
fn script(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn git(dir: &Path, args: &[&str]) -> String {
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
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Runs the CLI in `repo` with a private store and extra environment variables.
fn cli(repo: &Path, store: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"));
    cmd.arg("-C")
        .arg(repo)
        .args(args)
        .env("NANOANALYZER_STORE", store);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn stdout(out: &Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout.clone()).unwrap()
}

/// A repository with four commits that each rewrite five `.rs` files and a README, so that a
/// blobless clone lacks the blobs of every commit but the last.
fn history(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    for c in 1..=4 {
        for f in 1..=5 {
            fs::write(
                dir.join(format!("lib{f}.rs")),
                format!("pub fn f{c}_{f}() {{}}\n"),
            )
            .unwrap();
        }
        fs::write(dir.join("README.md"), format!("readme {c}\n")).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", &format!("c{c}")]);
    }
}

/// A blobless clone of `history`, served from a local bare repository that allows filters.
struct Partial {
    _dir: TempDir,
    full: PathBuf,
    remote: PathBuf,
    clone: PathBuf,
}

impl Partial {
    fn new() -> Partial {
        let dir = TempDir::new().unwrap();
        let full = dir.path().join("full");
        let remote = dir.path().join("remote.git");
        let clone = dir.path().join("clone");
        fs::create_dir(&full).unwrap();
        history(&full);
        git(
            dir.path(),
            &[
                "clone",
                "-q",
                "--bare",
                full.to_str().unwrap(),
                "remote.git",
            ],
        );
        git(&remote, &["config", "uploadpack.allowFilter", "true"]);
        git(
            &remote,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        git(
            dir.path(),
            &[
                "clone",
                "-q",
                "--filter=blob:none",
                &format!("file://{}", remote.display()),
                "clone",
            ],
        );
        Partial {
            _dir: dir,
            full,
            remote,
            clone,
        }
    }

    /// Ids of the objects in the tree of `rev` that the clone does not have.
    fn missing(&self, rev: &str) -> Vec<String> {
        git(
            &self.clone,
            &[
                "rev-list",
                "--objects",
                "--missing=print",
                &format!("{rev}^{{tree}}"),
            ],
        )
        .lines()
        .filter_map(|l| l.strip_prefix('?').map(str::to_string))
        .collect()
    }
}

/// A blobless clone fetches each missing blob on demand, one `git fetch` per blob, from inside
/// `git cat-file --batch`. Each fetch can start a detached `git gc`, which repacks and writes a
/// commit-graph while later fetches run. A fetch that runs during that gc fails with "in the
/// commit graph file but not in the object database", and the run fails. The upload-pack
/// wrapper here runs the gc inside every fetch after the first, which puts the race in the same
/// place every time. nanoanalyzer must fetch the missing `.rs` blobs it needs in one fetch.
#[test]
fn partial_clone_fetches_missing_blobs_in_one_fetch() {
    let p = Partial::new();
    let calls = p.clone.join(".git/fetches.log");
    let wrapper = p.clone.join(".git/upload-pack.sh");
    script(
        &wrapper,
        &format!(
            "#!/bin/sh\n\
             echo fetch >> '{calls}'\n\
             if [ \"$(wc -l < '{calls}')\" -gt 1 ]; then\n\
             env -u GIT_DIR git -C '{clone}' gc --quiet >/dev/null 2>&1\n\
             fi\n\
             exec git-upload-pack \"$@\"\n",
            calls = calls.display(),
            clone = p.clone.display()
        ),
    );
    git(
        &p.clone,
        &[
            "config",
            "remote.origin.uploadpack",
            wrapper.to_str().unwrap(),
        ],
    );
    // Any automatic gc would run in the foreground and leave a commit-graph behind.
    git(&p.clone, &["config", "gc.autoPackLimit", "1"]);
    git(&p.clone, &["config", "gc.autoDetach", "false"]);
    let before = p.missing("HEAD~2");
    assert_eq!(before.len(), 6, "five .rs blobs and the README are missing");

    let store = TempDir::new().unwrap();
    let got = stdout(&cli(&p.clone, store.path(), &[], &["index", "HEAD~2"]));
    let full_store = TempDir::new().unwrap();
    let want = stdout(&cli(&p.full, full_store.path(), &[], &["index", "HEAD~2"]));
    assert_eq!(got, want, "same root digest as a full clone");
    assert_eq!(
        fs::read_to_string(&calls).unwrap(),
        "fetch\n",
        "one fetch for all missing blobs"
    );
    // Only the `.rs` blobs were fetched, not the README.
    assert_eq!(p.missing("HEAD~2").len(), 1);
    // The fetch did not start a gc that could race with the next run's fetch.
    assert!(!p.clone.join(".git/objects/info/commit-graph").exists());

    // A second revision fetches its own blobs in one more fetch.
    fs::write(&calls, "").unwrap();
    let diff = stdout(&cli(
        &p.clone,
        store.path(),
        &[],
        &["item-diff", "HEAD~3", "HEAD~2"],
    ));
    assert!(diff.contains("+ fn f2_1"), "{diff}");
    assert!(diff.contains("- fn f1_1"), "{diff}");
    assert_eq!(fs::read_to_string(&calls).unwrap(), "fetch\n");
}

/// If the promisor remote cannot be reached, the error says which blobs could not be fetched
/// and from where, not `object <id>: ` with an empty header.
#[test]
fn partial_clone_with_unreachable_remote_fails_clearly() {
    let p = Partial::new();
    fs::rename(&p.remote, p.remote.with_extension("gone")).unwrap();
    let store = TempDir::new().unwrap();
    let out = cli(&p.clone, store.path(), &[], &["index", "HEAD~2"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    let last = err.lines().last().unwrap_or_default();
    assert!(
        last.starts_with(
            "nanoanalyzer: cannot fetch 5 missing blobs from promisor remote `origin`"
        ),
        "{err}"
    );
}
