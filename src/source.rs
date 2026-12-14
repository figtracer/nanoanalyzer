//! Where trees and blobs come from. Git today; a nanoversion client can implement the same
//! trait later, since both address objects by content hash.

use std::{
    ffi::OsStr,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

/// Hex object id of a tree or a blob.
pub type ObjectId = String;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Tree,
    /// A regular or executable file. Symlinks and submodules are left out.
    Blob,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub name: String,
    pub kind: EntryKind,
    pub id: ObjectId,
}

pub trait ObjectSource {
    /// Entries of a tree, in the source's canonical order.
    fn tree(&mut self, id: &str) -> io::Result<Vec<TreeEntry>>;
    fn blob(&mut self, id: &str) -> io::Result<Vec<u8>>;

    /// Whether blobs can be missing locally and fetched on demand, as in a partial clone.
    /// Then derivation lists the blobs it will read and calls [`ObjectSource::prefetch`].
    fn partial(&self) -> bool {
        false
    }

    /// Makes the listed blobs under the trees `roots` local, in one round trip where possible.
    fn prefetch(&mut self, _roots: &[ObjectId], _blobs: &[ObjectId]) -> io::Result<()> {
        Ok(())
    }

    /// Whether an object is here, without fetching it.
    fn present(&mut self, _id: &str) -> io::Result<bool> {
        Ok(true)
    }
}

/// A git command in `repo`. Replace objects are ignored: `git replace` would make an id read
/// another object's content, and records are stored by id for every repository.
fn git(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo).env("GIT_NO_REPLACE_OBJECTS", "1");
    cmd
}

/// The `git cat-file --batch` that reads objects.
fn cat_file(repo: &Path) -> Command {
    let mut cmd = git(repo);
    cmd.args(["cat-file", "--batch"]);
    cmd
}

/// The start of the error of a read whose `git cat-file` has exited.
const EXITED: &str = "git cat-file exited";

/// A commit of [`GitSource::path_log`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub commit: ObjectId,
    /// The first parent, if any.
    pub parent: Option<ObjectId>,
    /// The commit date, `YYYY-MM-DD`.
    pub date: String,
    pub subject: String,
}

/// Reads objects from a git repository through one long-lived `git cat-file --batch`.
pub struct GitSource {
    repo: std::path::PathBuf,
    /// Promisor remotes, in the order git tries them. Empty unless this is a partial clone.
    promisors: Vec<String>,
    /// The `git cat-file --batch` that reads objects. One that exits (a failed on-demand
    /// fetch in a partial clone ends it) is started again, so the next read works.
    cat: Batch,
    /// Objects read through `cat-file`, and their bytes.
    objects: u64,
    object_bytes: u64,
    /// The `git cat-file --batch-check` that resolves revision names, replace objects
    /// followed, once one was asked.
    names: Option<Batch>,
}

/// A long-lived `git cat-file` child and its pipes.
struct Batch {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Batch {
    fn start(mut cmd: Command) -> io::Result<Batch> {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Batch {
            child,
            stdin,
            stdout,
        })
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl GitSource {
    /// The objects read so far through `git cat-file`, and their total size in bytes.
    pub fn objects_read(&self) -> (u64, u64) {
        (self.objects, self.object_bytes)
    }

    pub fn open(repo: &Path) -> io::Result<GitSource> {
        let out = git(repo)
            .args(["rev-parse", "--git-dir"])
            .stdout(Stdio::null())
            .output()?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.lines().next().unwrap_or_default();
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "{}: {}",
                    repo.display(),
                    err.strip_prefix("fatal: ").unwrap_or(err)
                ),
            ));
        }
        Ok(GitSource {
            repo: repo.to_path_buf(),
            promisors: promisor_remotes(repo)?,
            cat: Batch::start(cat_file(repo))?,
            objects: 0,
            object_bytes: 0,
            names: None,
        })
    }

    /// Resolves any revision to the id of its root tree. Unlike object reads, this follows
    /// replace objects, as `git log` does, so a revision across `git replace --graft` resolves.
    /// It only picks an id; the content of that id is still read without replacements.
    pub fn resolve_tree(&mut self, rev: impl AsRef<OsStr>) -> io::Result<ObjectId> {
        let mut spec = rev.as_ref().to_os_string();
        spec.push("^{tree}");
        self.rev_parse(rev.as_ref(), &spec)
    }

    /// Resolves a revision to a commit id, as [`GitSource::resolve_tree`] resolves a tree.
    pub fn resolve_commit(&mut self, rev: impl AsRef<OsStr>) -> io::Result<ObjectId> {
        let mut spec = rev.as_ref().to_os_string();
        spec.push("^{commit}");
        self.rev_parse(rev.as_ref(), &spec)
    }

    /// The id that `spec` names, through one long-lived `git cat-file --batch-check` that
    /// follows replace objects, started on first use: a session resolves many revisions, and
    /// a process for each costs milliseconds. It reads the refs again for each name, so a
    /// moved branch resolves to its new commit. A name that holds a line break, which no line
    /// of the batch can carry, goes to `git rev-parse`.
    fn rev_parse(&mut self, rev: &OsStr, spec: &OsStr) -> io::Result<ObjectId> {
        let unknown = || {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("unknown revision `{}`", name_text(rev.as_encoded_bytes())),
            )
        };
        let bytes = spec.as_encoded_bytes();
        if bytes.contains(&b'\n') || bytes.contains(&b'\r') {
            let out = Command::new("git")
                .arg("-C")
                .arg(&self.repo)
                .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
                .arg(spec)
                .output()?;
            if !out.status.success() {
                return Err(unknown());
            }
            return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
        }
        if self.names.is_none() {
            // Never fetches: a missing object answers `missing` (see `present`).
            let mut cmd = Command::new("git");
            cmd.arg("-C")
                .arg(&self.repo)
                .env("GIT_NO_LAZY_FETCH", "1")
                .args(["cat-file", "--batch-check=%(objectname) %(objecttype)"]);
            self.names = Some(Batch::start(cmd)?);
        }
        let names = self.names.as_mut().expect("started");
        names.stdin.write_all(bytes)?;
        names.stdin.write_all(b"\n")?;
        names.stdin.flush()?;
        let mut line = String::new();
        if names.stdout.read_line(&mut line)? == 0 {
            return Err(io::Error::other("git cat-file --batch-check exited"));
        }
        // `<id> <type>`, or `<name> missing` and `<name> ambiguous`, whose name may hold
        // spaces: the last word says which.
        match line.trim_end().rsplit_once(' ') {
            Some((id, "commit" | "tree" | "blob" | "tag")) => Ok(id.to_string()),
            _ => Err(unknown()),
        }
    }

    /// The tree of the working tree: the tracked files as they are on disk, and the
    /// untracked ones that are not ignored, as `git add -A` would stage them. The tree is
    /// written to the object store through a copy of the index, as `git stash create` writes
    /// one; the index and the refs of the repository do not change.
    pub fn worktree_tree(&self) -> io::Result<ObjectId> {
        let run = |cmd: &mut Command| -> io::Result<String> {
            let out = cmd.output()?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                return Err(io::Error::other(format!("git: {}", err.trim())));
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        let index = run(git(&self.repo).args([
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "index",
        ]))?;
        let copy = std::env::temp_dir().join(format!("nanoanalyzer-index-{}", std::process::id()));
        // A copy keeps the cached file times, so only changed files are hashed. It keeps the
        // index's own time too: git compares whole seconds, and hashes again the files
        // changed in the second of the index, which their times cannot tell from the cached
        // ones. A repository with no index yet starts from an empty one.
        match std::fs::copy(&index, &copy) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            Err(_) => {}
            Ok(_) => {
                let time = std::fs::metadata(&index)?.modified()?;
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&copy)?
                    .set_modified(time)?;
            }
        }
        let tree = run(git(&self.repo)
            .env("GIT_INDEX_FILE", &copy)
            .args(["add", "-A"]))
        .and_then(|_| {
            run(git(&self.repo)
                .env("GIT_INDEX_FILE", &copy)
                .arg("write-tree"))
        });
        let _ = std::fs::remove_file(&copy);
        tree
    }

    /// The full name of a ref, such as `refs/heads/x` for `x`, or `None` for a revision that
    /// is not a ref.
    pub fn full_ref_name(&self, rev: &str) -> io::Result<Option<String>> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["rev-parse", "--symbolic-full-name", "--end-of-options", rev])
            .output()?;
        // rev-parse echoes `--end-of-options` on a line of its own before the name.
        let text = String::from_utf8_lossy(&out.stdout);
        let name = text.lines().last().unwrap_or("").trim().to_string();
        Ok((out.status.success() && name.starts_with("refs/")).then_some(name))
    }

    /// The best common ancestor of two commits, as `git merge-base` picks it, or `None` if
    /// they have no common history.
    pub fn merge_base(&self, a: &str, b: &str) -> io::Result<Option<ObjectId>> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["merge-base", "--end-of-options", a, b])
            .output()?;
        match out.status.code() {
            Some(0) => Ok(Some(
                String::from_utf8_lossy(&out.stdout).trim().to_string(),
            )),
            Some(1) => Ok(None),
            _ => Err(io::Error::other(format!(
                "git merge-base {a} {b}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))),
        }
    }

    /// The full names of the refs that match a `git for-each-ref` pattern, such as
    /// `refs/heads/agent/*`, sorted.
    pub fn refs_matching(&self, pattern: &str) -> io::Result<Vec<String>> {
        let out = git(&self.repo)
            .args([
                "for-each-ref",
                "--format=%(refname)",
                "--end-of-options",
                pattern,
            ])
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "git for-each-ref {pattern}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let mut refs: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .collect();
        refs.sort();
        Ok(refs)
    }

    /// The tree of a commit, read from the commit object.
    pub fn commit_tree(&mut self, commit: &str) -> io::Result<ObjectId> {
        let raw = self.object(commit, "commit")?;
        let text = String::from_utf8_lossy(&raw);
        text.lines()
            .next()
            .and_then(|l| l.strip_prefix("tree "))
            .map(str::to_string)
            .ok_or_else(|| io::Error::other(format!("commit {commit} has no tree")))
    }

    /// The newest `n` commits up to `commit` that change `path`, as `git log` lists them.
    pub fn path_log(&self, commit: &str, path: &str, n: usize) -> io::Result<Vec<LogEntry>> {
        let out = git(&self.repo)
            .args(["log", "--format=%H%x09%P%x09%cs%x09%s", &format!("-n{n}")])
            .arg(commit)
            .args(["--", path])
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "git log {commit} -- {path}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        Ok(text
            .lines()
            .filter_map(|l| {
                let mut f = l.splitn(4, '\t');
                let (id, parents, date) = (f.next()?, f.next()?, f.next()?);
                Some(LogEntry {
                    commit: id.to_string(),
                    parent: parents
                        .split(' ')
                        .next()
                        .filter(|p| !p.is_empty())
                        .map(str::to_string),
                    date: date.to_string(),
                    subject: f.next().unwrap_or_default().to_string(),
                })
            })
            .collect())
    }

    fn object(&mut self, id: &str, want: &str) -> io::Result<Vec<u8>> {
        let read = self.read_object(id, want);
        if let Err(e) = &read
            && e.to_string().starts_with(EXITED)
            && let Ok(cat) = Batch::start(cat_file(&self.repo))
        {
            // This read fails; the next one goes to a new `cat-file`.
            self.cat = cat;
        }
        read
    }

    fn read_object(&mut self, id: &str, want: &str) -> io::Result<Vec<u8>> {
        // If cat-file has exited, the write fails with a broken pipe and the read sees end of
        // file. Neither must look like a closed stdout, which the CLI treats as success.
        let exited = || io::Error::other(format!("{EXITED} while reading object {id}"));
        let cat = &mut self.cat;
        writeln!(cat.stdin, "{id}")
            .and_then(|()| cat.stdin.flush())
            .map_err(|_| exited())?;
        let mut header = String::new();
        if cat.stdout.read_line(&mut header)? == 0 {
            return Err(exited());
        }
        let mut parts = header.split_whitespace();
        let (Some(_), Some(kind), Some(size)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("object {id}: {}", header.trim()),
            ));
        };
        let size: usize = size
            .parse()
            .map_err(|_| crate::codec::invalid("bad object size"))?;
        let mut data = vec![0; size + 1];
        cat.stdout.read_exact(&mut data).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                exited()
            } else {
                e
            }
        })?;
        data.pop();
        self.objects += 1;
        self.object_bytes += data.len() as u64;
        if kind != want {
            return Err(crate::codec::invalid(&format!(
                "object {id} is a {kind}, not a {want}"
            )));
        }
        Ok(data)
    }
}

/// The promisor remotes of a partial clone, in the order git's on-demand fetch tries them:
/// `remote.<name>.promisor` remotes in config order, then `extensions.partialClone`.
fn promisor_remotes(repo: &Path) -> io::Result<Vec<String>> {
    let out = git(repo)
        .args([
            "config",
            "--get-regexp",
            r"^(remote\..+\.promisor|extensions\.partialclone)$",
        ])
        .stderr(Stdio::null())
        .output()?;
    let mut remotes = Vec::new();
    let mut extension = None;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, "true"));
        if key == "extensions.partialclone" {
            extension = Some(value.to_string());
        } else if let Some(name) = key
            .strip_prefix("remote.")
            .and_then(|k| k.strip_suffix(".promisor"))
            && matches!(
                value.to_ascii_lowercase().as_str(),
                "true" | "yes" | "on" | "1"
            )
            && !remotes.iter().any(|r| r == name)
        {
            remotes.push(name.to_string());
        }
    }
    if let Some(name) = extension
        && !remotes.contains(&name)
    {
        remotes.push(name);
    }
    Ok(remotes)
}

impl ObjectSource for GitSource {
    fn tree(&mut self, id: &str) -> io::Result<Vec<TreeEntry>> {
        // Raw tree format: `<octal mode> <name>\0<binary id>`, repeated.
        let raw = self.object(id, "tree")?;
        let id_len = id.len() / 2;
        let mut entries = Vec::new();
        let mut rest = raw.as_slice();
        while !rest.is_empty() {
            let bad = || crate::codec::invalid("malformed tree object");
            let sp = rest.iter().position(|&b| b == b' ').ok_or_else(bad)?;
            let nul = rest.iter().position(|&b| b == 0).ok_or_else(bad)?;
            if nul < sp || rest.len() < nul + 1 + id_len {
                return Err(bad());
            }
            let mode = &rest[..sp];
            let name = name_text(&rest[sp + 1..nul]);
            let oid: String = rest[nul + 1..nul + 1 + id_len]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            rest = &rest[nul + 1 + id_len..];
            // As git's `canon_mode`: the file type bits decide, so the zero-padded `040000`
            // of some old tools is a directory and the `100664` of early git is a file.
            // Symlinks (120000) and submodules (160000) are not followed.
            let kind = match octal(mode).ok_or_else(bad)? & 0o170000 {
                0o040000 => EntryKind::Tree,
                0o100000 => EntryKind::Blob,
                _ => continue,
            };
            entries.push(TreeEntry {
                name,
                kind,
                id: oid,
            });
        }
        Ok(entries)
    }

    fn blob(&mut self, id: &str) -> io::Result<Vec<u8>> {
        self.object(id, "blob")
    }

    fn partial(&self) -> bool {
        !self.promisors.is_empty()
    }

    fn present(&mut self, id: &str) -> io::Result<bool> {
        match self.rev_parse(id.as_ref(), id.as_ref()) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Fetches the listed blobs that are missing in one `git fetch`. Left to `cat-file`, git
    /// would fetch each blob on its own. That is slow, and each fetch can start a detached
    /// `git gc` that races with the next fetch.
    fn prefetch(&mut self, roots: &[ObjectId], blobs: &[ObjectId]) -> io::Result<()> {
        if self.promisors.is_empty() || blobs.is_empty() || roots.is_empty() {
            return Ok(());
        }
        // `--missing=print` lists missing objects as `?<id>` and never fetches.
        let out = git(&self.repo)
            .args([
                "rev-list",
                "--objects",
                "--missing=print",
                "--end-of-options",
            ])
            .args(roots)
            .stderr(Stdio::piped())
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "git rev-list --missing=print {}: {}",
                roots.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let mut missing: Vec<&str> = std::str::from_utf8(&out.stdout)
            .map_err(|_| crate::codec::invalid("git rev-list printed non-UTF-8"))?
            .lines()
            .filter_map(|l| l.strip_prefix('?'))
            .collect();
        missing.sort_unstable();
        let mut want: Vec<&str> = blobs
            .iter()
            .map(String::as_str)
            .filter(|b| missing.binary_search(b).is_ok())
            .collect();
        want.sort_unstable();
        want.dedup();
        if want.is_empty() {
            return Ok(());
        }
        let mut errors = Vec::new();
        for remote in &self.promisors {
            match fetch(&self.repo, remote, &want)? {
                None => return Ok(()),
                Some(err) => errors.push(err),
            }
        }
        Err(io::Error::other(format!(
            "cannot fetch {} missing blobs from promisor remote {}: {}",
            want.len(),
            self.promisors
                .iter()
                .map(|r| format!("`{r}`"))
                .collect::<Vec<_>>()
                .join(", "),
            errors.join("; ")
        )))
    }
}

/// A tree entry mode: octal digits only, as git's tree parser requires.
fn octal(mode: &[u8]) -> Option<u32> {
    if mode.is_empty() || !mode.iter().all(|b| (b'0'..=b'7').contains(b)) {
        return None;
    }
    // Like git, keep the low bits of an overlong mode.
    Some(mode.iter().fold(0u32, |m, b| m << 3 | u32::from(b - b'0')))
}

/// Fetches objects by id from `remote` the way git's on-demand fetch does, but without
/// starting automatic maintenance. Returns git's error output if the fetch fails.
///
/// The fetch does not read the commit-graph. A `git gc` started by another process can write a
/// new commit-graph and repack while the fetch runs; a fetch that reads that graph with its old
/// pack list dies with "in the commit graph file but not in the object database". Without the
/// graph, a lookup that misses rescans the packs.
fn fetch(repo: &Path, remote: &str, ids: &[&str]) -> io::Result<Option<String>> {
    let mut child = git(repo)
        .args([
            "-c",
            "core.commitGraph=false",
            "-c",
            "fetch.negotiationAlgorithm=noop",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--recurse-submodules=no",
            "--filter=blob:none",
            "--no-auto-gc",
            "--stdin",
            "--end-of-options",
            remote,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut input = ids.join("\n");
    input.push('\n');
    // git reads all of stdin before it talks to the remote, so this cannot deadlock on stderr.
    let written = stdin.write_all(input.as_bytes());
    drop(stdin);
    let out = child.wait_with_output()?;
    if out.status.success() {
        written.map_err(|e| io::Error::other(format!("git fetch {remote}: {e}")))?;
        return Ok(None);
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let err: Vec<&str> = err
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    Ok(Some(if err.is_empty() {
        format!("git fetch {remote}: {}", out.status)
    } else {
        err.join(" ")
    }))
}

/// A tree entry name or an argument as text. Bytes that are not UTF-8 become `\xNN`, so
/// distinct names stay distinct; a lossy decoding would map them all to U+FFFD. A backslash
/// that the name itself has before `x` and two hex digits becomes `\x5c`, so such a name
/// cannot read as an escape: every `\xNN` in the text is an escape, and the spelling is
/// one-to-one.
pub fn name_text(bytes: &[u8]) -> String {
    let mut name = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        // Bytes that are not UTF-8 are never ASCII, so an escape cannot span two chunks.
        let valid = chunk.valid();
        for (i, c) in valid.char_indices() {
            if c == '\\' && is_escape(&valid.as_bytes()[i + 1..]) {
                name.push_str("\\x5c");
            } else {
                name.push(c);
            }
        }
        for b in chunk.invalid() {
            name.push_str(&format!("\\x{b:02x}"));
        }
    }
    name
}

/// Whether `rest` starts with `x` and two hex digits: the tail of a `\xNN` escape.
fn is_escape(rest: &[u8]) -> bool {
    matches!(rest, [b'x', a, b, ..] if a.is_ascii_hexdigit() && b.is_ascii_hexdigit())
}
