//! Where trees and blobs come from. Git today; a nanoversion client can implement the same
//! trait later, since both address objects by content hash.

use std::{
    ffi::OsStr,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use crate::commitgraph::{Changed, CommitGraph};
use crate::symtree::{deeper, hex, join};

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

/// A path whose blob differs between the two trees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathChange {
    pub path: String,
    pub old: bool,
    pub new: bool,
}

/// The paths of the blobs that differ between two trees, in path order. Equal subtrees are
/// not read.
pub fn changed_paths<S: ObjectSource>(
    source: &mut S,
    old: Option<&str>,
    new: Option<&str>,
    prefix: &str,
    depth: usize,
    out: &mut Vec<PathChange>,
) -> io::Result<()> {
    let mut read = |id: Option<&str>| id.map_or(Ok(Vec::new()), |id| source.tree(id));
    let (mut a, mut b) = (read(old)?, read(new)?);
    a.sort_by(|x, y| x.name.cmp(&y.name));
    b.sort_by(|x, y| x.name.cmp(&y.name));
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        let order = match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) => x.name.cmp(&y.name),
            (Some(_), None) => std::cmp::Ordering::Less,
            _ => std::cmp::Ordering::Greater,
        };
        let x = a.get(i).filter(|_| order.is_le());
        let y = b.get(j).filter(|_| order.is_ge());
        i += usize::from(x.is_some());
        j += usize::from(y.is_some());
        if let (Some(x), Some(y)) = (x, y)
            && x.id == y.id
            && x.kind == y.kind
        {
            continue;
        }
        let name = &x.or(y).expect("one side").name;
        let path = join(prefix, name);
        let is = |e: Option<&TreeEntry>, kind| e.is_some_and(|e| e.kind == kind);
        if is(x, EntryKind::Blob) || is(y, EntryKind::Blob) {
            out.push(PathChange {
                path: path.clone(),
                old: is(x, EntryKind::Blob),
                new: is(y, EntryKind::Blob),
            });
        }
        let trees = [x, y].map(|e| {
            e.filter(|e| e.kind == EntryKind::Tree)
                .map(|e| e.id.clone())
        });
        if trees.iter().any(Option::is_some) {
            let [old, new] = &trees;
            let below = deeper(depth)?;
            changed_paths(source, old.as_deref(), new.as_deref(), &path, below, out)?;
        }
    }
    Ok(())
}

/// The start of the error of a read whose `git cat-file` has exited.
const EXITED: &str = "git cat-file exited";

/// A commit of [`GitSource::path_log`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub commit: ObjectId,
    /// The commit date, `YYYY-MM-DD`, as `git log --format=%cs` prints it.
    pub date: String,
    /// As `git log --format=%s` prints it.
    pub subject: String,
    /// The path's blob in the first parent and in the commit, if it is there.
    pub old: Option<ObjectId>,
    pub new: Option<ObjectId>,
    /// The first parent and its tree, and the commit's tree.
    pub parent: Option<(ObjectId, ObjectId)>,
    pub tree: ObjectId,
}

/// A commit that [`GitSource::path_log`] read.
struct Node {
    id: ObjectId,
    /// None for a commit of `.git/shallow`, as git takes it.
    parents: Vec<ObjectId>,
    tree: ObjectId,
    /// The committer's time in seconds, which orders the walk.
    time: i64,
    /// The `%cs` date and the `%s` subject, once the commit object is read: a commit of the
    /// commit-graph has none until the log lists it.
    said: Option<(String, String)>,
    /// The position in the commit-graph, whose filters may say that a path did not change.
    pos: Option<u32>,
    /// `(path id, parent index, differs)`: whether the entry at a path, a directory or a
    /// file, differs from that of a parent, as walks learnt it, sorted.
    known: Vec<(u32, u32, bool)>,
}

/// What the walks of [`GitSource::path_log`] read: a session reads each commit and tree once.
enum Walked {
    /// No walk yet: `.git/shallow` is not read.
    New,
    Ready(Box<Graph>),
}

/// The commits and trees that walks read, sorted by id, and the paths that they asked.
struct Graph {
    /// The commits of `.git/shallow`, sorted.
    shallow: Vec<ObjectId>,
    nodes: Vec<Node>,
    /// Raw tree objects, and their bytes.
    trees: Vec<(ObjectId, Vec<u8>)>,
    tree_bytes: usize,
    /// Paths by id, and the ids in path order.
    paths: Vec<String>,
    order: Vec<u32>,
    /// `(commit, path id, blob)` that walks looked up, sorted.
    blobs: Vec<(ObjectId, u32, Option<ObjectId>)>,
    /// The last [`LOGS`] answers of [`GitSource::path_log`], by `(commit, path id, n)`.
    logs: Vec<((ObjectId, u32, usize), Vec<LogEntry>)>,
    /// The repository's commit-graph, if it has one that git would read.
    commit_graph: Option<CommitGraph>,
    pub stats: WalkStats,
}

/// What history walks read, for `--stats`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalkStats {
    /// Commits read from the commit-graph, and as objects.
    pub graph_commits: u64,
    pub object_commits: u64,
    /// First-parent checks that a changed-path filter answered, so that no tree was read,
    /// and those it could not.
    pub filter_no: u64,
    pub filter_maybe: u64,
}

/// The answers of [`GitSource::path_log`] that a [`Graph`] keeps.
const LOGS: usize = 256;

/// The sort key of an entry of [`Graph::blobs`].
fn blob_key(b: &(ObjectId, u32, Option<ObjectId>)) -> (&str, u32) {
    (b.0.as_str(), b.1)
}

/// The commits, and the trees, that a [`Graph`] keeps before it drops them all.
const GRAPH_NODES: usize = 1 << 16;

/// The bytes of raw trees that a [`Graph`] keeps before it drops them all: what a walk learnt
/// of each directory stays in [`Node::known`].
const TREE_BYTES: usize = 1 << 20;

impl Graph {
    /// The id of a path, given one if it has none.
    fn path_id(&mut self, path: &str) -> u32 {
        let paths = &self.paths;
        let k = self
            .order
            .partition_point(|&i| paths[i as usize].as_str() < path);
        if let Some(&i) = self.order.get(k)
            && self.paths[i as usize] == path
        {
            return i;
        }
        let i = self.paths.len() as u32;
        self.paths.push(path.to_string());
        self.order.insert(k, i);
        i
    }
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
    /// What [`GitSource::path_log`] has read.
    walked: Walked,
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
            walked: Walked::New,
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

    /// The newest `n` commits up to `commit` that change `path`, as `git log -n<n> <commit>
    /// -- <path>` lists them: by committer time, newest first, with git's default history
    /// simplification. A commit whose blob equals a parent's is not listed, and the walk
    /// follows only that parent; one that differs from every parent is listed, and the walk
    /// follows them all. A change of mode alone is not a change here.
    pub fn path_log(&mut self, commit: &str, path: &str, n: usize) -> io::Result<Vec<LogEntry>> {
        if let Walked::New = self.walked {
            self.walked = Walked::Ready(Box::new(Graph {
                shallow: self.shallow()?,
                nodes: Vec::new(),
                trees: Vec::new(),
                tree_bytes: 0,
                paths: Vec::new(),
                order: Vec::new(),
                blobs: Vec::new(),
                logs: Vec::new(),
                commit_graph: self.commit_graph()?,
                stats: WalkStats::default(),
            }));
        }
        let key = (commit.to_string(), self.graph().path_id(path), n);
        let g = self.graph();
        if let Some(l) = g.logs.iter().find(|l| l.0 == key) {
            return Ok(l.1.clone());
        }
        let out = self.walk_log(commit, path, n)?;
        let g = self.graph();
        if g.logs.len() >= LOGS {
            g.logs.remove(0);
        }
        g.logs.push((key, out.clone()));
        Ok(out)
    }

    /// [`GitSource::path_log`], walked.
    fn walk_log(&mut self, commit: &str, path: &str, n: usize) -> io::Result<Vec<LogEntry>> {
        // `(time, commit)`, newest first; a commit goes after those of the same time, as
        // git's `commit_list_insert_by_date` puts it.
        let mut queue: Vec<(i64, ObjectId)> = Vec::new();
        let mut seen: Vec<ObjectId> = vec![commit.to_string()];
        let start = self.node(commit)?;
        queue.push((self.graph().nodes[start].time, commit.to_string()));
        let mut out = Vec::new();
        while out.len() < n && !queue.is_empty() {
            let (_, at) = queue.remove(0);
            let node = self.node(&at)?;
            let (tree, parents) = {
                let n = &self.graph().nodes[node];
                (n.tree.clone(), n.parents.clone())
            };
            // The first parent with the same blob, if one has it; a root has it if the path
            // is not there.
            let same = match parents.is_empty() {
                true => match self.graph_blob(&at, path)? {
                    Some(_) => None,
                    None => Some(None),
                },
                false => {
                    let mut same = None;
                    for k in 0..parents.len() {
                        if !self.differs(&at, k, &tree, path)? {
                            same = Some(Some(k));
                            break;
                        }
                    }
                    same
                }
            };
            let follow = match same {
                Some(Some(k)) => &parents[k..k + 1],
                _ => &parents[..],
            };
            for p in follow {
                let k = seen.partition_point(|s| s < p);
                if seen.get(k) == Some(p) {
                    continue;
                }
                seen.insert(k, p.clone());
                let node = self.node(p)?;
                let time = self.graph().nodes[node].time;
                let k = queue.partition_point(|q| q.0 >= time);
                queue.insert(k, (time, p.clone()));
            }
            if same.is_none() {
                let old = match parents.first() {
                    Some(p) => self.graph_blob(p, path)?,
                    None => None,
                };
                let new = self.graph_blob(&at, path)?;
                let (date, subject) = self.said(&at)?;
                let parent = match parents.first() {
                    Some(p) => {
                        let k = self.node(p)?;
                        Some((p.clone(), self.graph().nodes[k].tree.clone()))
                    }
                    None => None,
                };
                out.push(LogEntry {
                    date,
                    subject,
                    commit: at,
                    old,
                    new,
                    parent,
                    tree,
                });
            }
        }
        Ok(out)
    }

    /// What the walks read so far, if one ran.
    pub fn walk_stats(&self) -> WalkStats {
        match &self.walked {
            Walked::Ready(g) => g.stats,
            Walked::New => WalkStats::default(),
        }
    }

    /// The date and subject of a commit of the graph, its object read if the commit-graph
    /// gave the rest.
    fn said(&mut self, id: &str) -> io::Result<(String, String)> {
        let node = self.node(id)?;
        if let Some(said) = &self.graph().nodes[node].said {
            return Ok(said.clone());
        }
        let raw = self.object(id, "commit")?;
        let read = parse_commit(id.to_string(), &raw)?;
        let said = read.said.expect("read from the object");
        let node = self.node(id)?;
        self.graph().nodes[node].said = Some(said.clone());
        Ok(said)
    }

    /// The commit-graph, unless git would not read it: in a shallow repository, with replace
    /// refs or grafts, or with `core.commitGraph` off.
    fn commit_graph(&self) -> io::Result<Option<CommitGraph>> {
        let out = git(&self.repo)
            .args([
                "rev-parse",
                "--git-path",
                "objects",
                "--git-path",
                "info/grafts",
            ])
            .args(["--git-path", "shallow"])
            .output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let paths: Vec<std::path::PathBuf> =
            text.lines().map(|l| self.repo.join(l.trim())).collect();
        let [objects, grafts, shallow] = paths.as_slice() else {
            return Ok(None);
        };
        if grafts.exists() || shallow.exists() {
            return Ok(None);
        }
        let config = git(&self.repo)
            .args(["config", "--bool", "core.commitGraph"])
            .output()?;
        if String::from_utf8_lossy(&config.stdout).trim() == "false" {
            return Ok(None);
        }
        let replace = git(&self.repo)
            .args(["for-each-ref", "--count=1", "--format=x", "refs/replace/"])
            .output()?;
        if !replace.stdout.is_empty() {
            return Ok(None);
        }
        Ok(CommitGraph::open(objects))
    }

    fn graph(&mut self) -> &mut Graph {
        match &mut self.walked {
            Walked::Ready(g) => g,
            Walked::New => unreachable!("made ready by `path_log`"),
        }
    }

    /// The commits of `.git/shallow`, sorted: git takes them to have no parents.
    fn shallow(&self) -> io::Result<Vec<ObjectId>> {
        let out = git(&self.repo)
            .args(["rev-parse", "--git-path", "shallow"])
            .output()?;
        let file = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let file = self.repo.join(file);
        let mut ids: Vec<ObjectId> = match std::fs::read_to_string(&file) {
            Ok(text) => text.split_whitespace().map(str::to_string).collect(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        ids.sort_unstable();
        Ok(ids)
    }

    /// The index of a commit in [`Graph::nodes`], read if it is not there.
    fn node(&mut self, id: &str) -> io::Result<usize> {
        let g = self.graph();
        let k = g.nodes.partition_point(|n| n.id.as_str() < id);
        if g.nodes.get(k).is_some_and(|n| n.id == id) {
            return Ok(k);
        }
        let g = self.graph();
        let from_graph = g.commit_graph.as_ref().and_then(|cg| {
            let pos = cg.position(id)?;
            let c = cg.commit(pos)?;
            Some(Node {
                id: id.to_string(),
                parents: c.parents,
                tree: c.tree,
                time: c.time,
                said: None,
                pos: Some(pos),
                known: Vec::new(),
            })
        });
        let mut node = match from_graph {
            Some(node) => {
                self.graph().stats.graph_commits += 1;
                node
            }
            None => {
                let raw = self.object(id, "commit")?;
                self.graph().stats.object_commits += 1;
                parse_commit(id.to_string(), &raw)?
            }
        };
        let g = self.graph();
        if g.shallow.binary_search_by(|s| s.as_str().cmp(id)).is_ok() {
            node.parents.clear();
        }
        if g.nodes.len() >= GRAPH_NODES {
            g.nodes.clear();
        }
        let k = g.nodes.partition_point(|n| n.id.as_str() < id);
        g.nodes.insert(k, node);
        Ok(k)
    }

    /// Whether the blob at `path` differs between a commit, whose tree is `new`, and its
    /// parent `k`: one is a blob there and the entries differ, as [`changed_paths`] would list
    /// it. Equal subtrees are not read, and what a walk learnt of each directory of the path
    /// is kept, so a walk of another path under it reads no tree there.
    fn differs(&mut self, commit: &str, k: usize, new: &str, path: &str) -> io::Result<bool> {
        let ends = path.match_indices('/').map(|(i, _)| i).chain([path.len()]);
        let ids: Vec<u32> = ends.map(|e| self.graph().path_id(&path[..e])).collect();
        let node = self.node(commit)?;
        let known = &self.graph().nodes[node].known;
        for (i, &id) in ids.iter().enumerate() {
            let key = (id, k as u32);
            match known.binary_search_by_key(&key, |s| (s.0, s.1)) {
                Ok(j) if !known[j].2 => return Ok(false),
                Ok(_) if i + 1 == ids.len() => return Ok(true),
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        // The changed-path filter of the first parent: no tree is read if it says no change.
        if let (0, Some(pos)) = (k, self.graph().nodes[node].pos) {
            let g = self.graph();
            let said = g.commit_graph.as_ref().map(|cg| cg.changed(pos, path));
            if said == Some(Changed::No) {
                g.stats.filter_no += 1;
                let last = *ids.last().expect("a path has a part");
                let known = &mut g.nodes[node].known;
                if let Err(j) = known.binary_search_by_key(&(last, 0), |s| (s.0, s.1)) {
                    known.insert(j, (last, 0, false));
                }
                return Ok(false);
            }
            g.stats.filter_maybe += 1;
        }
        let parent = self.graph().nodes[node].parents[k].clone();
        let parent = self.node(&parent)?;
        let old = self.graph().nodes[parent].tree.clone();
        let (mut a, mut b) = (Some(old), Some(new.to_string()));
        let mut learnt = Vec::new();
        let mut parts = path.split('/').enumerate().peekable();
        let mut differs = false;
        while let Some((i, part)) = parts.next() {
            if a == b {
                break;
            }
            let (x, y) = (
                self.child(a.as_deref(), part)?,
                self.child(b.as_deref(), part)?,
            );
            if parts.peek().is_none() {
                let blob =
                    |e: &Option<TreeEntry>| e.as_ref().is_some_and(|e| e.kind == EntryKind::Blob);
                differs = (blob(&x) || blob(&y)) && x != y;
                learnt.push((ids[i], differs));
                break;
            }
            learnt.push((ids[i], x != y));
            let tree = |e: Option<TreeEntry>| e.filter(|e| e.kind == EntryKind::Tree).map(|e| e.id);
            (a, b) = (tree(x), tree(y));
        }
        let node = self.node(commit)?;
        let known = &mut self.graph().nodes[node].known;
        for (id, d) in learnt {
            let key = (id, k as u32);
            if let Err(j) = known.binary_search_by_key(&key, |s| (s.0, s.1)) {
                known.insert(j, (id, k as u32, d));
            }
        }
        Ok(differs)
    }

    /// The entry `name` of a tree that a walk reads, if the tree and the entry are there.
    fn child(&mut self, tree: Option<&str>, name: &str) -> io::Result<Option<TreeEntry>> {
        let Some(tree) = tree else { return Ok(None) };
        let g = self.graph();
        let mut k = g.trees.partition_point(|t| t.0.as_str() < tree);
        if g.trees.get(k).is_none_or(|t| t.0 != tree) {
            let raw = self.object(tree, "tree")?;
            let g = self.graph();
            if g.tree_bytes + raw.len() > TREE_BYTES {
                g.trees.clear();
                g.tree_bytes = 0;
            }
            g.tree_bytes += raw.len();
            k = g.trees.partition_point(|t| t.0.as_str() < tree);
            g.trees.insert(k, (tree.to_string(), raw));
        }
        let mut found = None;
        raw_entries(&self.graph().trees[k].1, tree.len() / 2, |kind, raw, id| {
            if name_is(raw, name) {
                found = Some(TreeEntry {
                    name: name.to_string(),
                    kind,
                    id: hex(id),
                });
            }
            found.is_none()
        })?;
        Ok(found)
    }

    /// The blob at `path` in a commit of the graph.
    fn graph_blob(&mut self, commit: &str, path: &str) -> io::Result<Option<ObjectId>> {
        let g = self.graph();
        let id = g.path_id(path);
        let k = g.blobs.partition_point(|b| blob_key(b) < (commit, id));
        if let Some(b) = g.blobs.get(k).filter(|b| blob_key(b) == (commit, id)) {
            return Ok(b.2.clone());
        }
        let node = self.node(commit)?;
        let mut at = Some(self.graph().nodes[node].tree.clone());
        let mut parts = path.split('/').peekable();
        let mut blob = None;
        while let Some(part) = parts.next() {
            let e = self.child(at.as_deref(), part)?;
            match (e, parts.peek().is_none()) {
                (Some(e), true) if e.kind == EntryKind::Blob => blob = Some(e.id),
                (Some(e), false) if e.kind == EntryKind::Tree => at = Some(e.id),
                _ => break,
            }
        }
        let g = self.graph();
        if g.blobs.len() >= GRAPH_NODES {
            g.blobs.clear();
        }
        let k = g.blobs.partition_point(|b| blob_key(b) < (commit, id));
        g.blobs.insert(k, (commit.to_string(), id, blob.clone()));
        Ok(blob)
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

/// A commit object's tree, parents, committer time, `%cs` date and `%s` subject.
fn parse_commit(id: ObjectId, raw: &[u8]) -> io::Result<Node> {
    let bad = || io::Error::other(format!("commit {id} is malformed"));
    let (head, message) = match raw.windows(2).position(|w| w == b"\n\n") {
        Some(k) => (&raw[..k], &raw[k + 2..]),
        None => (raw, &[][..]),
    };
    let (mut tree, mut parents, mut time, mut date) = (None, Vec::new(), None, None);
    for line in head.split(|&b| b == b'\n') {
        let line = String::from_utf8_lossy(line);
        if let Some(t) = line.strip_prefix("tree ") {
            tree = Some(t.to_string());
        } else if let Some(p) = line.strip_prefix("parent ") {
            parents.push(p.to_string());
        } else if let Some(c) = line.strip_prefix("committer ") {
            // `Name <email> <seconds> <+hhmm>`: the date in the committer's zone.
            let mut f = c.rsplit(' ');
            let (zone, secs) = (f.next().ok_or_else(bad)?, f.next().ok_or_else(bad)?);
            let secs: i64 = secs.parse().map_err(|_| bad())?;
            let sign = if zone.starts_with('-') { -1 } else { 1 };
            let hhmm: i64 = zone
                .trim_start_matches(['+', '-'])
                .parse()
                .map_err(|_| bad())?;
            time = Some(secs);
            date = Some(civil_date(
                secs + sign * (hhmm / 100 * 3600 + hhmm % 100 * 60),
            ));
        }
    }
    // As git's `format_subject`: blank lines skipped, then the first paragraph's lines, their
    // trailing white space dropped, joined by spaces.
    let mut lines = message
        .split(|&b| b == b'\n')
        .map(|l| l.trim_ascii_end())
        .skip_while(|l| l.is_empty());
    let mut subject = Vec::new();
    for line in lines.by_ref().take_while(|l| !l.is_empty()) {
        if !subject.is_empty() {
            subject.push(b' ');
        }
        subject.extend_from_slice(line);
    }
    Ok(Node {
        tree: tree.ok_or_else(bad)?,
        parents,
        time: time.ok_or_else(bad)?,
        said: Some((
            date.ok_or_else(bad)?,
            String::from_utf8_lossy(&subject).into_owned(),
        )),
        pos: None,
        known: Vec::new(),
        id,
    })
}

/// `YYYY-MM-DD` of a count of seconds since 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil_date(secs: i64) -> String {
    let z = secs.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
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
        let raw = self.object(id, "tree")?;
        let mut entries = Vec::new();
        raw_entries(&raw, id.len() / 2, |kind, name, oid| {
            entries.push(TreeEntry {
                name: name_text(name),
                kind,
                id: hex(oid),
            });
            true
        })?;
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
/// Calls `each` with `(kind, name, id)` of the entries of a raw tree object, as written, until
/// it returns false. Symlinks and submodules are left out.
fn raw_entries(
    raw: &[u8],
    id_len: usize,
    mut each: impl FnMut(EntryKind, &[u8], &[u8]) -> bool,
) -> io::Result<()> {
    // Raw tree format: `<octal mode> <name>\0<binary id>`, repeated.
    let mut rest = raw;
    while !rest.is_empty() {
        let bad = || crate::codec::invalid("malformed tree object");
        let sp = rest.iter().position(|&b| b == b' ').ok_or_else(bad)?;
        let nul = rest.iter().position(|&b| b == 0).ok_or_else(bad)?;
        if nul < sp || rest.len() < nul + 1 + id_len {
            return Err(bad());
        }
        let (mode, name, id) = (
            &rest[..sp],
            &rest[sp + 1..nul],
            &rest[nul + 1..nul + 1 + id_len],
        );
        rest = &rest[nul + 1 + id_len..];
        // As git's `canon_mode`: the file type bits decide, so the zero-padded `040000` of
        // some old tools is a directory and the `100664` of early git is a file. Symlinks
        // (120000) and submodules (160000) are not followed.
        let kind = match octal(mode).ok_or_else(bad)? & 0o170000 {
            0o040000 => EntryKind::Tree,
            0o100000 => EntryKind::Blob,
            _ => continue,
        };
        if !each(kind, name, id) {
            break;
        }
    }
    Ok(())
}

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
/// Whether [`name_text`] of `raw` is `name`, without building it for a plain name.
fn name_is(raw: &[u8], name: &str) -> bool {
    match std::str::from_utf8(raw) {
        Ok(plain) if !plain.contains('\\') => plain == name,
        _ => name_text(raw) == name,
    }
}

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
