//! `history`: the commits that changed one item, newest first, from the first-parent walk of
//! its file. Each commit says how: the signature, the body or the attributes changed, the item
//! was renamed in its file, moved from another file, or added.
//!
//! The walk follows `git log -- <path>` of the item's file (see [`GitSource::path_log`]) and
//! diffs the outlines of each commit's blobs. At a rename or a move it goes on with the old
//! name or path from the commit's first parent.

use std::io::{self, Write};

use crate::{
    cli::{JSON_VERSION, Session},
    json::js,
    outline::{Item, Outline},
    query::{self, Change},
    source::{LogEntry, ObjectId, ObjectSource, PathChange, changed_paths},
};

/// File commits that one walk reads before it stops, so an item of a busy file has an end.
pub const MAX_FILE_COMMITS: usize = 2000;

/// The changes that `history` lists of an item.
pub const LIMIT: usize = 50;

/// How a commit changed the item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum How {
    /// The parts of item-diff that changed: `signature`, `body`, `attrs`.
    Changed(Vec<&'static str>),
    /// Renamed in its file, from the old qualified name; the parts that changed too.
    Renamed {
        from: String,
        parts: Vec<&'static str>,
    },
    /// Moved here from another file; the parts that changed too.
    Moved {
        from: String,
        parts: Vec<&'static str>,
    },
    Added,
}

impl How {
    /// The words of the change, as `history` and `context` print them.
    pub fn text(&self) -> String {
        let with = |head: String, parts: &[&str]| match parts.is_empty() {
            true => head,
            false => format!("{head}, {}", parts.join(", ")),
        };
        match self {
            How::Changed(parts) => parts.join(", "),
            How::Renamed { from, parts } => with(format!("renamed from {from}"), parts),
            How::Moved { from, parts } => with(format!("moved from {from}"), parts),
            How::Added => "added".to_string(),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            How::Changed(_) => "changed",
            How::Renamed { .. } => "renamed",
            How::Moved { .. } => "moved",
            How::Added => "added",
        }
    }
}

/// One commit that changed the item.
#[derive(Clone, Debug)]
pub struct Step {
    pub commit: ObjectId,
    pub date: String,
    pub subject: String,
    /// The item's file and qualified name after the commit.
    pub path: String,
    pub name: String,
    pub how: How,
    /// How many file commits the walk read before this one.
    pub file_commit: usize,
}

/// What [`walk`] found, and why it stopped.
#[derive(Clone, Debug, Default)]
pub struct History {
    pub steps: Vec<Step>,
    /// File commits read.
    pub file_commits: usize,
    /// The walk reached the item's first commit, or its file's.
    pub complete: bool,
    /// Why the walk stopped early: a blob that the partial clone lacks.
    pub stopped: Option<String>,
}

/// Where the walk is: the item's file and name at a commit.
struct At {
    commit: ObjectId,
    path: String,
    name: String,
}

/// The latest changes of the item `it` of `path` at `commit`: at most `limit` steps from at
/// most `file_commits` commits of its files.
pub fn walk(
    s: &mut Session,
    commit: &str,
    path: &str,
    it: &Item,
    limit: usize,
    file_commits: usize,
) -> io::Result<History> {
    let mut at = At {
        commit: commit.to_string(),
        path: path.to_string(),
        name: it.qualified_name(),
    };
    let mut out = History::default();
    // Commits of the current path already read: the log of a larger `n` repeats them.
    let mut read = 0;
    let mut n = 8;
    while out.steps.len() < limit && out.file_commits < file_commits {
        // No more commits than the limit lets the walk read: a log of more goes on down the
        // repository's history to find commits that are never read.
        let want = n.min(read + file_commits - out.file_commits);
        let log = s.ix.source.path_log(&at.commit, &at.path, want)?;
        if log.len() <= read {
            out.complete = true;
            break;
        }
        let mut moved = None;
        for c in &log[read..] {
            if out.file_commits >= file_commits {
                break;
            }
            read += 1;
            let how = match change(s, c, &at) {
                Ok(how) => how,
                // A partial clone without the blob: keep what was found, fetch nothing.
                Err(e) if e.kind() == io::ErrorKind::NotFound && s.ix.source.partial() => {
                    out.stopped = Some(e.to_string());
                    return Ok(out);
                }
                Err(e) => return Err(e),
            };
            out.file_commits += 1;
            let Some(how) = how else {
                continue;
            };
            let next = match &how {
                How::Renamed { from, .. } => Some((at.path.clone(), from.clone())),
                How::Moved { from, .. } => Some((from.clone(), at.name.clone())),
                _ => None,
            };
            out.steps.push(Step {
                commit: c.commit.clone(),
                date: c.date.clone(),
                subject: c.subject.clone(),
                path: at.path.clone(),
                name: at.name.clone(),
                how: how.clone(),
                file_commit: out.file_commits - 1,
            });
            match (how, next, &c.parent) {
                (How::Added, ..) => {
                    out.complete = true;
                    return Ok(out);
                }
                // A move: the walk goes on in the other file from the parent.
                (How::Moved { .. }, Some((path, name)), Some((parent, _))) => {
                    moved = Some(At {
                        commit: parent.clone(),
                        path,
                        name,
                    });
                    break;
                }
                (How::Renamed { .. }, Some((_, name)), _) => at.name = name,
                _ => {}
            }
            if out.steps.len() >= limit || out.file_commits >= file_commits {
                break;
            }
        }
        if let Some(m) = moved {
            (at, read, n) = (m, 0, 8);
            continue;
        }
        n *= 4;
    }
    Ok(out)
}

/// How the commit of `c` changed the item `at.name` of `at.path`, if it did.
fn change(s: &mut Session, c: &LogEntry, at: &At) -> io::Result<Option<How>> {
    let (old, new) = (
        outline(s, c.old.as_ref(), &at.path)?,
        outline(s, c.new.as_ref(), &at.path)?,
    );
    let diff = query::diff_outlines(&old, &new);
    let mut added = None;
    for ch in &diff {
        match ch {
            Change::Changed { new: n, .. } if n.qualified_name() == at.name => {
                return Ok(Some(How::Changed(ch.parts())));
            }
            Change::Added(i) if i.qualified_name() == at.name => added = Some(i),
            _ => {}
        }
    }
    let Some(item) = added else {
        return Ok(None);
    };
    // Renamed in the file: a removed item of the same kind and container with the same body.
    let renamed = diff.iter().find_map(|ch| match ch {
        Change::Removed(o) if same_item(o, item) => Some(o),
        _ => None,
    });
    if let Some(o) = renamed {
        return Ok(Some(How::Renamed {
            from: o.qualified_name(),
            parts: parts(o, item),
        }));
    }
    // Moved from another file of the commit that had it and lost it.
    if let Some((_, parent_tree)) = &c.parent {
        let mut paths: Vec<PathChange> = Vec::new();
        changed_paths(
            &mut s.ix.source,
            Some(parent_tree),
            Some(&c.tree),
            "",
            0,
            &mut paths,
        )?;
        for p in paths
            .iter()
            .filter(|p| p.old && p.path != at.path && p.path.ends_with(".rs"))
        {
            let old = file_outline(s, parent_tree, &p.path)?;
            let Some(o) = old
                .items
                .iter()
                .find(|o| o.qualified_name() == at.name && o.kind == item.kind)
            else {
                continue;
            };
            let new = match p.new {
                true => file_outline(s, &c.tree, &p.path)?,
                false => Outline::default(),
            };
            if new
                .items
                .iter()
                .any(|n| n.qualified_name() == at.name && n.kind == item.kind)
            {
                continue;
            }
            return Ok(Some(How::Moved {
                from: p.path.clone(),
                parts: parts(o, item),
            }));
        }
    }
    Ok(Some(How::Added))
}

/// An item that another one may have become under a new name: same kind and container, and the
/// same body.
fn same_item(o: &Item, n: &Item) -> bool {
    o.kind == n.kind && o.container == n.container && o.body_hash == n.body_hash && o.name != n.name
}

/// The parts of item-diff that differ between two items.
fn parts(o: &Item, n: &Item) -> Vec<&'static str> {
    [
        (o.signature != n.signature, "signature"),
        (o.body_hash != n.body_hash, "body"),
        (o.attr_hash != n.attr_hash, "attrs"),
    ]
    .into_iter()
    .filter_map(|(on, s)| on.then_some(s))
    .collect()
}

fn outline(s: &mut Session, blob: Option<&ObjectId>, path: &str) -> io::Result<Outline> {
    match blob {
        Some(blob) => s.ix.local_outline_at(blob, path),
        None => Ok(Outline::default()),
    }
}

/// The outline of `path` in the tree `tree`, empty if it is not there.
fn file_outline(s: &mut Session, tree: &str, path: &str) -> io::Result<Outline> {
    match s.ix.find_file(tree, path)? {
        Some(blob) => s.ix.local_outline_at(&blob, path),
        None => Ok(Outline::default()),
    }
}

/// `# history <rev>`, then per item its heading and one line per commit, newest first.
pub fn write_text(
    out: &mut impl Write,
    rev: &str,
    items: &[(String, Item, History)],
) -> io::Result<()> {
    writeln!(out, "# history {rev}: {} items", items.len())?;
    for (path, it, h) in items {
        writeln!(out, "## {}  {path}:{}", it.qualified_name(), it.line)?;
        for step in &h.steps {
            let place = match (&step.path == path, step.name == it.qualified_name()) {
                (true, true) => String::new(),
                _ => format!("  ({} in {})", step.name, step.path),
            };
            writeln!(
                out,
                "  {} {} [{}] {}{place}",
                &step.commit[..10],
                step.date,
                step.how.text(),
                step.subject
            )?;
        }
        let end = match (&h.stopped, h.complete) {
            (Some(why), _) => format!("stopped: {why}"),
            (None, true) => "the first commit reached".to_string(),
            (None, false) => format!(
                "stopped: {} changes or {MAX_FILE_COMMITS} file commits",
                LIMIT
            ),
        };
        writeln!(out, "  ({} file commits read; {end})", h.file_commits)?;
    }
    Ok(())
}

pub fn write_json(
    out: &mut impl Write,
    rev: &str,
    target: &str,
    items: &[(String, Item, History)],
) -> io::Result<()> {
    write!(
        out,
        "{{\"version\":{JSON_VERSION},\"command\":\"history\",\"rev\":{},\"target\":{},\"items\":[",
        js(rev),
        js(target)
    )?;
    for (k, (path, it, h)) in items.iter().enumerate() {
        if k > 0 {
            write!(out, ",")?;
        }
        write!(
            out,
            "{{\"name\":{},\"path\":{},\"line\":{},\"complete\":{},\"stopped\":{},\"file_commits\":{},\"steps\":[",
            js(&it.qualified_name()),
            js(path),
            it.line,
            h.complete,
            h.stopped.as_deref().map_or("null".to_string(), js),
            h.file_commits
        )?;
        for (j, step) in h.steps.iter().enumerate() {
            if j > 0 {
                write!(out, ",")?;
            }
            let (parts, from): (&[&str], Option<&str>) = match &step.how {
                How::Changed(parts) => (parts, None),
                How::Renamed { from, parts } | How::Moved { from, parts } => (parts, Some(from)),
                How::Added => (&[], None),
            };
            let parts: Vec<String> = parts.iter().map(|p| js(p)).collect();
            write!(
                out,
                "{{\"commit\":{},\"date\":{},\"subject\":{},\"path\":{},\"name\":{},\"kind\":{},\"parts\":[{}],\"from\":{}}}",
                js(&step.commit),
                js(&step.date),
                js(&step.subject),
                js(&step.path),
                js(&step.name),
                js(step.how.kind()),
                parts.join(","),
                from.map_or("null".to_string(), js)
            )?;
        }
        write!(out, "]}}")?;
    }
    writeln!(out, "]}}")
}
