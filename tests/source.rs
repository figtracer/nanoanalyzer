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
        Partial::with(history)
    }

    /// A blobless clone of the repository that `history` builds.
    fn with(history: fn(&Path)) -> Partial {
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

    /// Serves the clone's fetches through a wrapper that logs each fetch and runs `shell`
    /// before it serves. Returns the log.
    fn wrap_fetches(&self, shell: &str) -> PathBuf {
        let calls = self.clone.join(".git/fetches.log");
        let wrapper = self.clone.join(".git/upload-pack.sh");
        script(
            &wrapper,
            &format!(
                "#!/bin/sh\n\
                 echo fetch >> '{calls}'\n\
                 {shell}\n\
                 exec git-upload-pack \"$@\"\n",
                calls = calls.display(),
            ),
        );
        git(
            &self.clone,
            &[
                "config",
                "remote.origin.uploadpack",
                wrapper.to_str().unwrap(),
            ],
        );
        calls
    }

    /// The number of fetches logged by [`Partial::wrap_fetches`].
    fn fetches(&self) -> usize {
        fs::read_to_string(self.clone.join(".git/fetches.log"))
            .unwrap_or_default()
            .lines()
            .count()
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

/// A shim for `git` whose `cat-file --batch` exits after `answers` requests (0 or 1), as if
/// the child had crashed. Other git commands run unchanged. Returns the `PATH` to use.
fn dying_cat_file(dir: &Path, answers: usize) -> String {
    let real = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let real = String::from_utf8(real.stdout).unwrap().trim().to_string();
    let bin = dir.join(format!("bin{answers}"));
    fs::create_dir_all(&bin).unwrap();
    let shim = bin.join("git");
    script(
        &shim,
        &format!(
            "#!/bin/sh\n\
             case \" $* \" in\n\
             *' cat-file --batch '*) {answer} exit 0;;\n\
             esac\n\
             exec '{real}' \"$@\"\n",
            answer = if answers == 1 {
                format!("read -r line; exec 0<&-; printf '%s\\n' \"$line\" | '{real}' \"$@\";")
            } else {
                "exec 0<&-;".to_string()
            }
        ),
    );
    format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

/// When `git cat-file` exits after an answer, the next request fails with a broken pipe. The
/// CLI treated every broken pipe as a closed stdout and exited 0 with no output, so a caller
/// saw an empty, successful answer. When it exits before an answer, the error was
/// `object <id>: ` with an empty header.
#[test]
fn cat_file_exit_mid_run_is_an_error() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir(&repo).unwrap();
    history(&repo);
    for answers in [1, 0] {
        let path = dying_cat_file(dir.path(), answers);
        let store = TempDir::new().unwrap();
        let out = cli(&repo, store.path(), &[("PATH", &path)], &["index", "HEAD"]);
        assert!(
            !out.status.success(),
            "answers {answers}: exit 0 with stdout {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.starts_with("nanoanalyzer: git cat-file exited"),
            "answers {answers}: {err}"
        );
    }
}

/// Records are keyed by object id and shared by every repository that uses the store. `git
/// replace` makes `cat-file` return another object's content for an id, so one repository's
/// replacement leaked into the outline that every other repository read for that id.
#[test]
fn replace_objects_do_not_leak_into_the_store() {
    let dir = TempDir::new().unwrap();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    for repo in [&a, &b] {
        fs::create_dir(repo).unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("lib.rs"), "pub fn real() {}\n").unwrap();
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-q", "-m", "c"]);
    }
    let blob = git(&a, &["rev-parse", "HEAD:lib.rs"]);
    fs::write(a.join("fake.rs"), "pub fn fake() {}\n").unwrap();
    let fake = git(&a, &["hash-object", "-w", "fake.rs"]);
    git(&a, &["replace", &blob, &fake]);

    let store = TempDir::new().unwrap();
    let outline = |repo: &Path| {
        stdout(&cli(
            repo,
            store.path(),
            &[],
            &["outline", "HEAD", "lib.rs"],
        ))
    };
    let in_a = outline(&a);
    // `b` has no replacement, so it must see its own blob.
    assert_eq!(outline(&b), "    1  pub fn real()\n");
    // A record must match its id, so `a` reads the blob without its replacement too.
    assert_eq!(in_a, "    1  pub fn real()\n");
}

/// A commit whose root tree is built from `(name bytes, content)` pairs, on top of `parent`.
fn commit_raw(repo: &Path, files: &[(&[u8], &str)], parent: Option<&str>) -> String {
    use std::io::Write;
    let mut list = Vec::new();
    for (name, text) in files {
        let path = repo.join(".git/blob.tmp");
        fs::write(&path, text).unwrap();
        let id = git(repo, &["hash-object", "-w", path.to_str().unwrap()]);
        write!(list, "100644 blob {id}\t").unwrap();
        list.extend_from_slice(name);
        list.push(0);
    }
    let mut mktree = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["mktree", "-z"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    mktree.stdin.take().unwrap().write_all(&list).unwrap();
    let out = mktree.wait_with_output().unwrap();
    assert!(out.status.success());
    let tree = String::from_utf8(out.stdout).unwrap().trim().to_string();
    let mut args = vec!["commit-tree", tree.as_str(), "-m", "c"];
    if let Some(p) = parent {
        args.extend(["-p", p]);
    }
    git(repo, &args)
}

/// Tree entry names that are not UTF-8 were decoded lossily, so `n\xff.rs` and `n\xfe.rs` were
/// both `n\u{fffd}.rs`. The two files then had one path, and `item-diff` missed the change to
/// one of them.
#[test]
fn non_utf8_names_stay_distinct() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    let c1 = commit_raw(
        repo,
        &[
            (b"n\xff.rs", "pub fn a() {}\n"),
            (b"n\xfe.rs", "pub fn b1() {}\n"),
        ],
        None,
    );
    let c2 = commit_raw(
        repo,
        &[
            (b"n\xff.rs", "pub fn a() {}\n"),
            (b"n\xfe.rs", "pub fn b2() {}\n"),
        ],
        Some(&c1),
    );
    let store = TempDir::new().unwrap();
    assert_eq!(
        stdout(&cli(repo, store.path(), &[], &["item-diff", &c1, &c2])),
        "n\\xfe.rs (modified)\n  \
         - fn b1  pub fn b1()\n  \
         + fn b2  pub fn b2()\n\
         # 1 files: 1 added, 1 removed, 0 changed items\n"
    );
    assert_eq!(
        stdout(&cli(
            repo,
            store.path(),
            &[],
            &["outline", &c2, "n\\xff.rs"]
        )),
        "    1  pub fn a()\n"
    );
}

/// Arguments were read with `std::env::args`, which panics on an argument that is not UTF-8.
/// A path argument that is not UTF-8 now names the file the way the index spells it.
#[test]
fn non_utf8_arguments_do_not_panic() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    let c = commit_raw(repo, &[(b"n\xff.rs", "pub fn a() {}\n")], None);
    let store = TempDir::new().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(repo)
        .args([
            OsStr::new("outline"),
            OsStr::new(&c),
            OsStr::from_bytes(b"n\xff.rs"),
        ])
        .env("NANOANALYZER_STORE", store.path())
        .output()
        .unwrap();
    assert_eq!(stdout(&out), "    1  pub fn a()\n");
}

/// A `-C` path that is missing or not a repository was reported as "unknown revision `HEAD`",
/// which sends the caller to look at the revision.
#[test]
fn wrong_repository_is_named_in_the_error() {
    let dir = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let missing = dir.path().join("missing");
    for (repo, cause) in [
        (dir.path(), "not a git repository"),
        (missing.as_path(), "cannot change to"),
    ] {
        let out = cli(repo, store.path(), &[], &["index", "HEAD"]);
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(
            err.starts_with(&format!("nanoanalyzer: {}: {cause}", repo.display())),
            "{err}"
        );
    }
}

/// A store that cannot be written gave "Permission denied (os error 13)" with no path, so the
/// caller could not tell the store from the repository.
#[test]
fn store_errors_name_the_path() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir(&repo).unwrap();
    history(&repo);
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    let store = locked.join("store");
    let out = cli(&repo, &store, &[], &["index", "HEAD"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.starts_with(&format!("nanoanalyzer: {}", store.display())),
        "{err}"
    );
    assert!(err.contains("Permission denied"), "{err}");
}

/// Records are renamed into place without an fsync, so a crash can leave an empty or cut
/// record. Such a record failed every later command that read it, in every repository that
/// shares the store, with "truncated record" and no path. A damaged record must be derived
/// again.
#[test]
fn damaged_store_records_are_derived_again() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir(&repo).unwrap();
    history(&repo);
    let store = TempDir::new().unwrap();
    let want = stdout(&cli(
        &repo,
        store.path(),
        &[],
        &["item-diff", "HEAD~1", "HEAD"],
    ));
    let mut records = Vec::new();
    let mut dirs = vec![store.path().to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else {
                records.push(p);
            }
        }
    }
    records.sort();
    assert!(records.len() > 4);
    for (i, r) in records.iter().enumerate() {
        let bytes = fs::read(r).unwrap();
        // Empty some records and cut others in half.
        fs::write(
            r,
            if i % 2 == 0 {
                &[][..]
            } else {
                &bytes[..bytes.len() / 2]
            },
        )
        .unwrap();
    }
    assert_eq!(
        stdout(&cli(
            &repo,
            store.path(),
            &[],
            &["item-diff", "HEAD~1", "HEAD"]
        )),
        want
    );
    assert_eq!(
        stdout(&cli(
            &repo,
            store.path(),
            &[],
            &["outline", "HEAD", "lib1.rs"]
        )),
        "    1  pub fn f4_1()\n"
    );
}

/// `NANOANALYZER_STORE=` (set but empty, as `NANOANALYZER_STORE=$UNSET_VAR` gives) put the
/// store in the current directory, which is often the repository itself. Empty means unset.
#[test]
fn empty_store_variable_means_the_default_store() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    let home = dir.path().join("home");
    fs::create_dir(&repo).unwrap();
    fs::create_dir(&home).unwrap();
    history(&repo);
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .args(["index", "HEAD"])
        .current_dir(&repo)
        .env("NANOANALYZER_STORE", "")
        .env("HOME", &home)
        .output()
        .unwrap();
    stdout(&out);
    assert_eq!(git(&repo, &["status", "--short"]), "");
    assert!(home.join(".nanoanalyzer/store").is_dir());
}

// Findings of the na-source verification (docs/proofs/verify-na-source.md).

/// The prefetch is one `git fetch`, but a `git gc` started by something else (a scheduled
/// `git maintenance`, an editor, another fetch) can still run while it does. Fetch then read
/// the new commit-graph with a stale pack list and died with "in the commit graph file but not
/// in the object database", so the command failed.
#[test]
fn partial_clone_survives_a_gc_during_the_prefetch() {
    let p = Partial::new();
    p.wrap_fetches(&format!(
        "env -u GIT_DIR git -C '{}' gc --quiet >/dev/null 2>&1",
        p.clone.display()
    ));
    let store = TempDir::new().unwrap();
    let got = stdout(&cli(&p.clone, store.path(), &[], &["index", "HEAD~2"]));
    let full_store = TempDir::new().unwrap();
    let want = stdout(&cli(&p.full, full_store.path(), &[], &["index", "HEAD~2"]));
    assert_eq!(got, want);
    assert_eq!(p.fetches(), 1);
}

/// `refs` reads the text of each file that mentions the identifier. When the outlines come from
/// the store, as they do when another clone of the project shares it, the blobs were never
/// prefetched, and git fetched each one on its own from inside `cat-file`: the slow path and
/// the gc race of na-source-1.
#[test]
fn refs_in_a_partial_clone_fetches_its_blobs_in_one_fetch() {
    fn calls_shared(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main"]);
        for c in 1..=2 {
            for f in 1..=5 {
                fs::write(
                    dir.join(format!("lib{f}.rs")),
                    format!("pub fn f{c}_{f}() {{ shared(); }}\n"),
                )
                .unwrap();
            }
            git(dir, &["add", "-A"]);
            git(dir, &["commit", "-q", "-m", &format!("c{c}")]);
        }
    }
    let p = Partial::with(calls_shared);
    p.wrap_fetches("");
    let store = TempDir::new().unwrap();
    // Another clone with every blob fills the shared store.
    stdout(&cli(&p.full, store.path(), &[], &["index", "HEAD~1"]));
    let want = stdout(&cli(
        &p.full,
        store.path(),
        &[],
        &["refs", "HEAD~1", "shared"],
    ));
    let got = stdout(&cli(
        &p.clone,
        store.path(),
        &[],
        &["refs", "HEAD~1", "shared"],
    ));
    assert_eq!(got, want);
    assert_eq!(
        want.lines().filter(|l| l.contains("shared()")).count(),
        5,
        "{want}"
    );
    assert_eq!(p.fetches(), 1, "one fetch for the five files");
}

/// The prefetch skips blobs whose outline record exists. A damaged record (na-source-8) exists
/// but reads as missing, so its blob was parsed again without being prefetched, and git fetched
/// each such blob on its own from inside `cat-file`.
#[test]
fn damaged_records_in_a_partial_clone_are_prefetched() {
    let p = Partial::new();
    p.wrap_fetches("");
    let store = TempDir::new().unwrap();
    let want = stdout(&cli(&p.full, store.path(), &[], &["index", "HEAD~2"]));
    let mut dirs = vec![store.path().to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(d).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                fs::write(&path, b"").unwrap();
            }
        }
    }
    let got = stdout(&cli(&p.clone, store.path(), &[], &["index", "HEAD~2"]));
    assert_eq!(got, want);
    assert_eq!(p.fetches(), 1, "one fetch for the five blobs");
}

/// Names that are not UTF-8 are spelled with `\xNN`, but a UTF-8 name may contain the text
/// `\xNN` itself. `n\xff.rs` (the byte 0xff) and `n\\xff.rs` (a backslash, then `xff`) then
/// had one path, and `item-diff` missed a change to one of them, as in na-source-4.
#[test]
fn escaped_names_do_not_collide_with_literal_backslashes() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    let c1 = commit_raw(
        repo,
        &[
            (b"n\xff.rs", "pub fn a() {}\n"),
            (b"n\\xff.rs", "pub fn b1() {}\n"),
        ],
        None,
    );
    let c2 = commit_raw(
        repo,
        &[
            (b"n\xff.rs", "pub fn a() {}\n"),
            (b"n\\xff.rs", "pub fn b2() {}\n"),
        ],
        Some(&c1),
    );
    let store = TempDir::new().unwrap();
    // The literal backslash is spelled `\x5c` where it would read as an escape.
    assert_eq!(
        stdout(&cli(repo, store.path(), &[], &["item-diff", &c1, &c2])),
        "n\\x5cxff.rs (modified)\n  \
         - fn b1  pub fn b1()\n  \
         + fn b2  pub fn b2()\n\
         # 1 files: 1 added, 1 removed, 0 changed items\n"
    );
    let outline = |path: &str| stdout(&cli(repo, store.path(), &[], &["outline", &c2, path]));
    assert_eq!(outline("n\\x5cxff.rs"), "    1  pub fn b2()\n");
    assert_eq!(outline("n\\xff.rs"), "    1  pub fn a()\n");
}

/// With `NANOANALYZER_STORE` unset and `HOME` empty, the default store `$HOME/.nanoanalyzer`
/// became `.nanoanalyzer` in the current directory, often the repository: the defect of
/// na-source-9, through `HOME`. An empty `HOME` must count as unset, which is an error.
#[test]
fn empty_home_does_not_put_the_store_in_the_current_directory() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir(&repo).unwrap();
    history(&repo);
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .args(["index", "HEAD"])
        .current_dir(&repo)
        .env_remove("NANOANALYZER_STORE")
        .env("HOME", "")
        .output()
        .unwrap();
    assert_eq!(git(&repo, &["status", "--short"]), "");
    assert!(!out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "nanoanalyzer: neither NANOANALYZER_STORE nor HOME is set\n"
    );
}

/// The fix of na-source-3 also ran `rev-parse` without replace objects. `git replace --graft`
/// is how git stitches histories, and `git log` and `git diff` follow it, but a revision across
/// the graft became an unknown revision. Revisions must resolve as git resolves them; only the
/// content read for an id must ignore replacements.
#[test]
fn revisions_follow_replace_grafts() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("lib.rs"), "pub fn old() {}\n").unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "old"]);
    let old = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "--orphan", "new"]);
    fs::write(repo.join("lib.rs"), "pub fn new() {}\n").unwrap();
    git(repo, &["commit", "-q", "-a", "-m", "new"]);
    let new = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["replace", "--graft", &new, &old]);
    assert_eq!(git(repo, &["rev-parse", "HEAD~1"]), old);

    let store = TempDir::new().unwrap();
    assert_eq!(
        stdout(&cli(
            repo,
            store.path(),
            &[],
            &["item-diff", "HEAD~1", "HEAD"]
        )),
        "lib.rs (modified)\n  \
         - fn old  pub fn old()\n  \
         + fn new  pub fn new()\n\
         # 1 files: 1 added, 1 removed, 0 changed items\n"
    );
}

/// Git reads a tree entry's mode by its file type bits (`canon_mode`): `040000` (zero-padded,
/// written by some old tools) is a directory, and `100664` (written by early git) is a regular
/// file. `git ls-tree`, `checkout` and `diff` show both; `git fsck` only warns about the first.
/// The tree parser matched the exact text `40000`, `100644` or `100755` and skipped the rest,
/// so such files and whole directories were silently left out of the index.
#[test]
fn tree_modes_are_read_as_git_reads_them() {
    use std::io::Write;
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    let hash = |text: &str| {
        let path = repo.join(".git/blob.tmp");
        fs::write(&path, text).unwrap();
        git(repo, &["hash-object", "-w", path.to_str().unwrap()])
    };
    let inner = hash("pub fn inner() {}\n");
    let old = hash("pub fn old_mode() {}\n");
    let sub = commit_raw(repo, &[(b"m.rs", "pub fn inner() {}\n")], None);
    let sub = git(repo, &["rev-parse", &format!("{sub}^{{tree}}")]);
    assert_eq!(git(repo, &["rev-parse", &format!("{sub}:m.rs")]), inner);
    let bin = |hex: &str| -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    };
    let mut raw = Vec::new();
    raw.extend_from_slice(b"100664 old.rs\0");
    raw.extend(bin(&old));
    raw.extend_from_slice(b"040000 src\0");
    raw.extend(bin(&sub));
    let path = repo.join(".git/tree.tmp");
    fs::File::create(&path).unwrap().write_all(&raw).unwrap();
    let tree = git(
        repo,
        &[
            "hash-object",
            "-t",
            "tree",
            "--literally",
            "-w",
            path.to_str().unwrap(),
        ],
    );
    assert_eq!(
        git(repo, &["ls-tree", "-r", "--name-only", &tree]),
        "old.rs\nsrc/m.rs"
    );
    let c = git(repo, &["commit-tree", &tree, "-m", "c"]);

    let store = TempDir::new().unwrap();
    let outline = |path: &str| stdout(&cli(repo, store.path(), &[], &["outline", &c, path]));
    assert_eq!(outline("old.rs"), "    1  pub fn old_mode()\n");
    assert_eq!(outline("src/m.rs"), "    1  pub fn inner()\n");
}

/// Combination of na-source's prefetch with na-queries' name records. A stored subdirectory
/// node whose name record is damaged has its names rebuilt from its files' outlines when its
/// parent node is built. The prefetch plan stopped at every stored node, so when those outlines
/// were damaged too, their blobs were parsed again without being prefetched, one fetch each.
#[test]
fn damaged_name_records_in_a_partial_clone_are_prefetched() {
    fn nested(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main"]);
        fs::create_dir(dir.join("sub")).unwrap();
        for c in 1..=3 {
            // `sub/` is the same in the first two commits and new in the last, so the clone
            // has none of the blobs of the first `sub/`.
            let s = if c == 3 { 3 } else { 1 };
            for f in 1..=5 {
                fs::write(
                    dir.join(format!("sub/m{f}.rs")),
                    format!("pub fn s{s}_{f}() {{}}\n"),
                )
                .unwrap();
            }
            fs::write(dir.join("lib.rs"), format!("pub fn top{c}() {{}}\n")).unwrap();
            git(dir, &["add", "-A"]);
            git(dir, &["commit", "-q", "-m", &format!("c{c}")]);
        }
    }
    let p = Partial::with(nested);
    p.wrap_fetches("");
    let store = TempDir::new().unwrap();
    // Another clone with every blob fills the shared store for the first commit.
    stdout(&cli(&p.full, store.path(), &[], &["index", "HEAD~2"]));
    let full_store = TempDir::new().unwrap();
    let want = stdout(&cli(&p.full, full_store.path(), &[], &["index", "HEAD~1"]));
    // Damage every name record and outline, and keep the symbol tree nodes.
    let mut dirs = vec![store.path().to_path_buf()];
    let mut damaged = 0;
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(d).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path
                .components()
                .any(|c| c.as_os_str() == "names" || c.as_os_str() == "outline")
            {
                fs::write(&path, b"").unwrap();
                damaged += 1;
            }
        }
    }
    assert!(damaged > 6, "{damaged}");
    // `HEAD~1` changes only `lib.rs`, so its root node is new and `sub/` is reused.
    let got = stdout(&cli(&p.clone, store.path(), &[], &["index", "HEAD~1"]));
    assert_eq!(got, want);
    assert_eq!(
        p.fetches(),
        1,
        "one fetch for lib.rs and the five blobs of sub/"
    );
}

/// Combination of the store's record check with the prefetch and `item-diff`. When the
/// symbol tree nodes of both revisions are stored, derivation reads nothing else and the
/// prefetch plan is empty. If outline records under them are damaged, as by a crash, the diff
/// parses those blobs again, and a partial clone fetched each one on its own from inside
/// `cat-file`: the slow path and the gc race of na-source-1.
#[test]
fn damaged_outlines_under_stored_nodes_are_prefetched_for_item_diff() {
    fn moves(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main"]);
        // `fn x` moves from a1.rs to b.rs in the second commit, and every file changes.
        let versions = [
            ("pub fn x() { 1; }\n", "pub fn z1() {}\n"),
            ("", "pub fn z2() {}\npub fn x() { 1; }\n"),
            ("", "pub fn z3() {}\n"),
        ];
        for (i, (a, b)) in versions.iter().enumerate() {
            for f in 1..=3 {
                let x = if f == 1 { *a } else { "" };
                fs::write(
                    dir.join(format!("a{f}.rs")),
                    format!("{x}pub fn a{f}_{i}() {{}}\n"),
                )
                .unwrap();
            }
            fs::write(dir.join("b.rs"), b).unwrap();
            git(dir, &["add", "-A"]);
            git(dir, &["commit", "-q", "-m", &format!("c{i}")]);
        }
    }
    let p = Partial::with(moves);
    p.wrap_fetches(&format!(
        "env -u GIT_DIR git -C '{}' gc --quiet >/dev/null 2>&1",
        p.clone.display()
    ));
    let store = TempDir::new().unwrap();
    // Another clone with every blob fills the shared store for both revisions.
    stdout(&cli(&p.full, store.path(), &[], &["index", "HEAD~2"]));
    stdout(&cli(&p.full, store.path(), &[], &["index", "HEAD~1"]));
    let full_store = TempDir::new().unwrap();
    let want = stdout(&cli(
        &p.full,
        full_store.path(),
        &[],
        &["item-diff", "HEAD~2", "HEAD~1"],
    ));
    assert!(want.contains("> fn x  from a1.rs"), "{want}");
    // Damage every outline record, and keep the symbol tree nodes and the name records.
    let mut dirs = vec![store.path().to_path_buf()];
    let mut damaged = 0;
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(d).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.components().any(|c| c.as_os_str() == "outline") {
                fs::write(&path, b"").unwrap();
                damaged += 1;
            }
        }
    }
    assert_eq!(damaged, 8);
    let got = stdout(&cli(
        &p.clone,
        store.path(),
        &[],
        &["item-diff", "HEAD~2", "HEAD~1"],
    ));
    assert_eq!(got, want);
    assert_eq!(
        p.fetches(),
        1,
        "one fetch for the eight blobs the diff reads"
    );
}

/// The same for the other queries: `outline`, `symbols`, `defs` and `refs` read outlines under
/// stored nodes, and with damaged records they parsed each blob again with a fetch of its own.
#[test]
fn damaged_outlines_under_stored_nodes_are_prefetched_for_queries() {
    for args in [
        &["symbols", "HEAD~2", "f1"][..],
        &["defs", "HEAD~2", "f1_3"],
        &["refs", "HEAD~2", "f1_3"],
        &["outline", "HEAD~2", "lib3.rs"],
    ] {
        let p = Partial::new();
        p.wrap_fetches(&format!(
            "env -u GIT_DIR git -C '{}' gc --quiet >/dev/null 2>&1",
            p.clone.display()
        ));
        let store = TempDir::new().unwrap();
        // Another clone with every blob fills the shared store.
        let want = stdout(&cli(&p.full, store.path(), &[], args));
        let mut dirs = vec![store.path().to_path_buf()];
        while let Some(d) = dirs.pop() {
            for e in fs::read_dir(d).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.components().any(|c| c.as_os_str() == "outline") {
                    fs::write(&path, b"").unwrap();
                }
            }
        }
        let got = stdout(&cli(&p.clone, store.path(), &[], args));
        assert_eq!(got, want, "{args:?}");
        assert!(p.fetches() <= 1, "{args:?}: {} fetches", p.fetches());
    }
}

/// The prefetch for damaged outlines asks `git rev-list --missing=print` which blobs are
/// missing, and walks every tree it has derived to answer. `item-diff` and the queries
/// prefetch all the outlines they will read at once, and then read each one, and each read of
/// a missing outline asked again for its own blob. So a command walked the whole tree once per
/// damaged outline: 1 + 10 walks for an `item-diff` of five changed files, and quadratic work
/// on a large repository. Each command should walk the trees once.
#[test]
fn damaged_outlines_are_listed_as_missing_once_per_command() {
    let mut wrong = Vec::new();
    for (args, walks) in [
        (&["item-diff", "HEAD~3", "HEAD~2"][..], 1),
        (&["symbols", "HEAD~2", "f"], 1),
        (&["defs", "HEAD~2", "f2_3"], 1),
        (&["outline", "HEAD~2", "lib3.rs"], 1),
        // `refs` also prefetches the blobs it reads lines from, with one more walk.
        (&["refs", "HEAD~2", "f2_3"], 2),
    ] {
        let p = Partial::new();
        let store = TempDir::new().unwrap();
        // Another clone with every blob fills the shared store.
        let want = stdout(&cli(&p.full, store.path(), &[], args));
        let mut dirs = vec![store.path().to_path_buf()];
        let mut damaged = 0;
        while let Some(d) = dirs.pop() {
            for e in fs::read_dir(d).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.components().any(|c| c.as_os_str() == "outline") {
                    fs::write(&path, b"").unwrap();
                    damaged += 1;
                }
            }
        }
        assert!(damaged >= 5, "{args:?}: {damaged}");
        let trace = store.path().join("trace.log");
        let got = stdout(&cli(
            &p.clone,
            store.path(),
            &[("GIT_TRACE", trace.to_str().unwrap())],
            args,
        ));
        assert_eq!(got, want, "{args:?}");
        let runs = fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .filter(|l| l.contains("git rev-list"))
            .count();
        if runs != walks {
            wrong.push(format!("{args:?}: {runs} tree walks, want {walks}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Two commits that change only the manifest: a blobless clone lacks the first manifest, and
/// has every `.rs` blob.
fn manifest_history(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn f() {}\npub fn g() { f() }\n",
    )
    .unwrap();
    for edition in ["2018", "2021"] {
        let manifest = format!("[package]\nname = \"k\"\nedition = \"{edition}\"\n");
        fs::write(dir.join("Cargo.toml"), manifest).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", edition]);
    }
}

/// In a blobless clone whose remote is gone, `git cat-file` dies trying to fetch the old
/// manifest that `callers` at the old revision reads. That call fails; the server's next call
/// answers.
#[test]
fn a_failed_fetch_does_not_end_the_mcp_session() {
    let p = Partial::with(manifest_history);
    fs::rename(&p.remote, p.remote.with_extension("gone")).unwrap();
    let store = TempDir::new().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(&p.clone)
        .arg("mcp")
        .env("NANOANALYZER_STORE", store.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let call = |id: u32, tool: &str, args: &str| {
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\"params\":{{\"name\":\"{tool}\",\"arguments\":{args}}}}}\n"
        )
    };
    let input = [
        "{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"t\",\"version\":\"1\"}}}\n".to_string(),
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n".to_string(),
        call(1, "callers", "{\"rev\":\"HEAD~1\",\"item\":\"f\"}"),
        call(2, "context", "{\"target\":\"src/lib.rs:1\",\"part\":\"all\"}"),
    ]
    .concat();
    use std::io::Write;
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    assert!(lines[1].contains("git cat-file exited"), "{}", lines[1]);
    assert!(!lines[2].contains("\"isError\":true"), "{}", lines[2]);
    assert!(lines[2].contains("pub fn f() {}"), "{}", lines[2]);
}

/// The history of a `context` reads old blobs, which a blobless clone lacks. It must not fetch
/// them one by one from inside `git cat-file` (each fetch can race a `git gc`, as above), and a
/// help like the history is not worth a fetch: it says that they are not in the clone.
#[test]
fn context_history_does_not_fetch_in_a_partial_clone() {
    let p = Partial::new();
    p.wrap_fetches("");
    let store = TempDir::new().unwrap();
    let out = stdout(&cli(
        &p.clone,
        store.path(),
        &[],
        &["context", "HEAD", "lib1.rs:1", "--part", "all"],
    ));
    assert!(out.contains("pub fn f4_1() {}"), "{out}");
    assert!(
        out.contains("unavailable: blob ") && out.contains(" is not in the partial clone"),
        "{out}"
    );
    assert_eq!(p.fetches(), 0, "{out}");
}

/// A repository whose `src/lib.rs` changes in its first two commits, then `n` commits that
/// touch only `other.txt`; with git's commit-graph and its changed-path filters if `graph`.
fn long_history(n: usize, graph: bool) -> TempDir {
    let dir = TempDir::new().unwrap();
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    fs::write(
        d.join("Cargo.toml"),
        "[package]\nname = \"k\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::create_dir_all(d.join("src")).unwrap();
    for k in 0..n {
        if k < 2 {
            let lib = format!("pub fn f() -> u32 {{\n    {k}\n}}\n\npub fn g() {{}}\n");
            fs::write(d.join("src/lib.rs"), lib).unwrap();
        }
        fs::write(d.join("other.txt"), format!("{k}\n")).unwrap();
        git(d, &["add", "-A"]);
        git(d, &["commit", "-q", "-m", &format!("c{k}")]);
    }
    if graph {
        git(
            d,
            &["commit-graph", "write", "--reachable", "--changed-paths"],
        );
    }
    dir
}

/// The `git objects read` of a command's counters.
fn objects_read(stderr: &[u8]) -> u64 {
    let text = String::from_utf8_lossy(stderr);
    let at = text.find("git objects read ").expect("counters") + "git objects read ".len();
    text[at..].split(' ').next().unwrap().parse().unwrap()
}

/// With git's commit-graph and its changed-path filters, the history walk of `context` reads
/// no commit object and no tree for the commits that did not change the file: the objects it
/// reads follow the file's commits, not the repository's.
#[test]
fn history_walk_reads_the_commit_graph() {
    let repo = long_history(202, true);
    let store = TempDir::new().unwrap();
    let out = cli(
        repo.path(),
        store.path(),
        &[("NANOANALYZER_COUNTERS", "1")],
        &["context", "HEAD", "src/lib.rs:1", "--part", "all"],
    );
    let text = stdout(&out);
    assert!(text.contains("## history"), "{text}");
    let read = objects_read(&out.stderr);
    assert!(read < 100, "{read} objects read for 202 commits");
}

/// A history with a side branch, a rename of the item, a move to another file and edits of
/// other files, walked with and without a commit-graph: the same steps, and the commits of
/// the file are those of `git log -- <path>`.
#[test]
fn history_is_the_same_with_the_commit_graph() {
    let dir = TempDir::new().unwrap();
    let d = dir.path();
    let commit = |files: &[(&str, &str)], msg: &str| {
        for (path, text) in files {
            let p = d.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        git(d, &["add", "-A"]);
        git(d, &["commit", "-q", "-m", msg]);
    };
    git(d, &["init", "-q", "-b", "main"]);
    let manifest = "[package]\nname = \"k\"\nedition = \"2021\"\n";
    commit(
        &[
            ("Cargo.toml", manifest),
            ("src/a.rs", "pub fn old() -> u32 {\n    1\n}\n"),
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/b.rs", ""),
        ],
        "add old",
    );
    commit(
        &[("src/a.rs", "pub fn new() -> u32 {\n    1\n}\n")],
        "rename",
    );
    git(d, &["checkout", "-q", "-b", "side"]);
    commit(
        &[("src/a.rs", "pub fn new() -> u32 {\n    2\n}\n")],
        "side body",
    );
    git(d, &["checkout", "-q", "main"]);
    commit(&[("README", "x")], "readme");
    git(d, &["merge", "-q", "--no-ff", "-m", "merge side", "side"]);
    commit(
        &[
            ("src/a.rs", ""),
            ("src/b.rs", "/// Doc.\npub fn new() -> u32 {\n    2\n}\n"),
        ],
        "move",
    );
    for k in 0..20 {
        commit(&[("README", &k.to_string())], "noise");
    }
    let run = |args: &[&str]| {
        let store = TempDir::new().unwrap();
        stdout(&cli(d, store.path(), &[], args))
    };
    let before = run(&["history", "HEAD", "new"]);
    let context = run(&["context", "HEAD", "new", "--part", "all"]);
    git(
        d,
        &["commit-graph", "write", "--reachable", "--changed-paths"],
    );
    assert_eq!(run(&["history", "HEAD", "new"]), before);
    assert_eq!(run(&["context", "HEAD", "new", "--part", "all"]), context);
    let lines: Vec<&str> = before
        .lines()
        .filter(|l| l.starts_with("  ") && l.contains(" ["))
        .collect();
    let words: Vec<&str> = lines
        .iter()
        .map(|l| l.split(" [").nth(1).unwrap())
        .collect();
    assert_eq!(
        words,
        [
            "moved from src/a.rs, attrs] move",
            "body] side body  (new in src/a.rs)",
            "renamed from old, signature] rename  (new in src/a.rs)",
            "added] add old  (old in src/a.rs)",
        ],
        "{before}"
    );
}

/// A history entry of `context` is as far as its commit is down the file's log: a change of
/// the item three file commits back ranks after one of the newest commit, as before the walk
/// listed steps.
#[test]
fn context_history_distance_is_the_file_commit() {
    let dir = TempDir::new().unwrap();
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    fs::write(
        d.join("Cargo.toml"),
        "[package]\nname = \"k\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::create_dir_all(d.join("src")).unwrap();
    for (k, body) in ["1", "2", "2", "2"].iter().enumerate() {
        let lib =
            format!("pub fn f() -> u32 {{\n    {body}\n}}\n\npub fn g() -> u32 {{\n    {k}\n}}\n");
        fs::write(d.join("src/lib.rs"), lib).unwrap();
        git(d, &["add", "-A"]);
        git(d, &["commit", "-q", "-m", &format!("c{k}")]);
    }
    let store = TempDir::new().unwrap();
    let out = stdout(&cli(
        d,
        store.path(),
        &[],
        &["--format", "json", "context", "HEAD", "f", "--part", "all"],
    ));
    // `f` changed in c1, the third commit of the file from the newest: index 2.
    let first = out
        .find("\"section\":\"history\"")
        .expect("a history entry");
    let want = "\"section\":\"history\",\"distance\":4,";
    assert!(out[first..].starts_with(want), "{out}");
}

/// `context` reads 5 commits of the target's file, and no more: a blob of an older commit is
/// not read (here it is gone, as in a blobless clone that holds the newest blobs only).
#[test]
fn context_history_reads_five_file_commits() {
    let dir = TempDir::new().unwrap();
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    fs::write(
        d.join("Cargo.toml"),
        "[package]\nname = \"k\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::create_dir_all(d.join("src")).unwrap();
    let mut blobs = Vec::new();
    for k in 0..10 {
        let f = if k == 9 { "2" } else { "1" };
        let lib =
            format!("pub fn f() -> u32 {{\n    {f}\n}}\n\npub fn g() -> u32 {{\n    {k}\n}}\n");
        fs::write(d.join("src/lib.rs"), lib).unwrap();
        git(d, &["add", "-A"]);
        git(d, &["commit", "-q", "-m", &format!("c{k}")]);
        let out = Command::new("git")
            .arg("-C")
            .arg(d)
            .args(["rev-parse", "HEAD:src/lib.rs"])
            .output()
            .unwrap();
        blobs.push(String::from_utf8(out.stdout).unwrap().trim().to_string());
    }
    // The blob of the 8th newest commit's parent, c2.
    let gone = &blobs[2];
    fs::remove_file(d.join(".git/objects").join(&gone[..2]).join(&gone[2..])).unwrap();
    let store = TempDir::new().unwrap();
    let out = stdout(&cli(
        d,
        store.path(),
        &[],
        &["context", "HEAD", "f", "--part", "all"],
    ));
    assert!(out.contains("[body] c9"), "{out}");
    assert!(!out.contains("unavailable"), "{out}");
}

/// In a blobless clone, `history` stops at the first blob the clone lacks, with the changes it
/// found, and fetches nothing.
#[test]
fn history_stops_at_a_blob_the_partial_clone_lacks() {
    let p = Partial::new();
    p.wrap_fetches("");
    let store = TempDir::new().unwrap();
    let out = stdout(&cli(
        &p.clone,
        store.path(),
        &[],
        &["history", "HEAD", "lib1.rs:1"],
    ));
    assert!(out.contains("## f4_1  lib1.rs:1"), "{out}");
    assert!(
        out.contains("stopped: blob ") && out.contains(" is not in the partial clone"),
        "{out}"
    );
    assert_eq!(p.fetches(), 0, "{out}");
}

/// `context` reads 5 commits of the target's file: when the file has them near the top, the
/// walk stops there and does not go down the rest of the repository's history.
#[test]
fn context_history_stops_after_five_file_commits() {
    let dir = TempDir::new().unwrap();
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    fs::write(
        d.join("Cargo.toml"),
        "[package]\nname = \"k\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::create_dir_all(d.join("src")).unwrap();
    for k in 0..106 {
        match k < 100 {
            true => fs::write(d.join("other.txt"), format!("{k}\n")).unwrap(),
            false => {
                let lib = format!("pub fn f() -> u32 {{\n    {k}\n}}\n");
                fs::write(d.join("src/lib.rs"), lib).unwrap()
            }
        }
        git(d, &["add", "-A"]);
        git(d, &["commit", "-q", "-m", &format!("c{k}")]);
    }
    let store = TempDir::new().unwrap();
    let out = cli(
        d,
        store.path(),
        &[("NANOANALYZER_COUNTERS", "1")],
        &["context", "HEAD", "f", "--part", "all"],
    );
    let read = objects_read(&out.stderr);
    assert!(
        read < 60,
        "{read} objects read for 6 file commits on top of 100"
    );
}
