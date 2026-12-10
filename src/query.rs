//! Queries over a derived symbol tree.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use crate::{
    outline::{self, Item, Kind, Outline, UseEdge},
    source::{EntryKind, ObjectId, ObjectSource},
    symtree::{Entry, Index, join},
};

#[derive(Clone, Debug)]
pub struct SymbolHit {
    pub path: String,
    pub item: Item,
    /// 0 exact, 1 exact ignoring case, 2 prefix, 3 substring, 4 subsequence.
    pub score: u8,
}

/// Items whose name matches `query`, best matches first. Matching ignores case; a query that
/// is not a substring still matches if its characters appear in order.
pub fn symbols<S: ObjectSource>(
    ix: &mut Index<S>,
    tree: &str,
    query: &str,
) -> io::Result<Vec<SymbolHit>> {
    let q = query.to_lowercase();
    let mut hits = Vec::new();
    for (path, blob) in ix.files(tree)? {
        for item in ix.outline(&blob)?.items {
            if item.kind == Kind::Use {
                continue;
            }
            let name = item.name.to_lowercase();
            let score = if item.name == query {
                0
            } else if name == q {
                1
            } else if name.starts_with(&q) {
                2
            } else if name.contains(&q) {
                3
            } else if is_subsequence(&q, &name) {
                4
            } else {
                continue;
            };
            hits.push(SymbolHit {
                path: path.clone(),
                item,
                score,
            });
        }
    }
    hits.sort_by(|a, b| (a.score, &a.path, a.item.line).cmp(&(b.score, &b.path, b.item.line)));
    Ok(hits)
}

#[derive(Clone, Debug)]
pub struct DefHit {
    pub path: String,
    pub item: Item,
    /// Lower is better.
    pub rank: u8,
    pub reason: &'static str,
}

/// Definitions named by `name`, which may be qualified (`a::b::Name`). With `from`, the `use`
/// edges of that file rank the candidates. The resolution is heuristic: it maps file paths to
/// module paths by the `src/` layout and follows neither re-exports nor macros.
pub fn defs<S: ObjectSource>(
    ix: &mut Index<S>,
    tree: &str,
    name: &str,
    from: Option<&str>,
) -> io::Result<Vec<DefHit>> {
    let segs: Vec<&str> = name.split("::").filter(|s| !s.is_empty()).collect();
    let Some((&last, qualifier)) = segs.split_last() else {
        return Ok(Vec::new());
    };
    let qualifier: Vec<&str> = qualifier
        .iter()
        .copied()
        .filter(|s| !matches!(*s, "crate" | "self" | "super"))
        .collect();

    let mut targets = Vec::new();
    let from_crate = from.map(|f| module_path(f).0);
    if let Some(from) = from
        && let Some(blob) = ix.find_file(tree, from)?
    {
        let (krate, module) = module_path(from);
        for u in ix.outline(&blob)?.uses {
            let path: Vec<&str> = u.path.split("::").collect();
            let leaf = path.last().copied().unwrap_or_default();
            if !u.glob && u.alias.as_deref().unwrap_or(leaf) != last {
                continue;
            }
            let base: Vec<String> = module.iter().chain(&u.container).cloned().collect();
            let (local, mut resolved, rest) = match path[0] {
                "crate" => (true, Vec::new(), &path[1..]),
                "self" => (true, base, &path[1..]),
                "super" => (
                    true,
                    base[..base.len().saturating_sub(1)].to_vec(),
                    &path[1..],
                ),
                _ => (false, Vec::new(), &path[..]),
            };
            for s in rest {
                if *s == "super" {
                    resolved.pop();
                } else {
                    resolved.push(s.to_string());
                }
            }
            let name = if u.glob {
                last.to_string()
            } else {
                resolved.pop().unwrap_or_default()
            };
            targets.push(UseTarget {
                krate: local.then(|| krate.clone()),
                module: resolved,
                name,
            });
        }
    }

    let mut hits = Vec::new();
    for (path, blob) in ix.files(tree)? {
        let (krate, module) = module_path(&path);
        for item in ix.outline(&blob)?.items {
            if item.name != last || matches!(item.kind, Kind::Use | Kind::Impl) {
                continue;
            }
            let full: Vec<&str> = module
                .iter()
                .map(String::as_str)
                .chain(item.container.iter().map(|s| segment_key(s)))
                .collect();
            if !qualifier.is_empty() && !full.ends_with(&qualifier) {
                continue;
            }
            let by_use = targets
                .iter()
                .find(|t| t.matches(&krate, &full, &item.name));
            let (rank, reason) = if from == Some(path.as_str()) {
                (0, "same file")
            } else if let Some(t) = by_use {
                if t.krate.is_some() {
                    (1, "use in from file")
                } else {
                    (2, "use from other crate")
                }
            } else if !qualifier.is_empty() {
                (2, "path suffix")
            } else if from_crate.as_ref() == Some(&krate) {
                (3, "same crate")
            } else {
                (4, "name")
            };
            hits.push(DefHit {
                path: path.clone(),
                item,
                rank,
                reason,
            });
        }
    }
    hits.sort_by(|a, b| (a.rank, &a.path, a.item.line).cmp(&(b.rank, &b.path, b.item.line)));
    Ok(hits)
}

/// The definition one `use` edge of the `from` file points at.
struct UseTarget {
    /// The crate dir for a `crate::`, `self::` or `super::` path; `None` for another crate.
    krate: Option<String>,
    module: Vec<String>,
    name: String,
}

impl UseTarget {
    /// A local target must match the module path exactly. Another crate's path matches by
    /// suffix, or by crate dir name plus module path, which fits workspace crates.
    fn matches(&self, krate: &str, full: &[&str], name: &str) -> bool {
        let eq =
            |a: &[&str], b: &[String]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y);
        if self.name != name {
            return false;
        }
        match &self.krate {
            Some(k) => k == krate && eq(full, &self.module),
            None => {
                let suffix = full.len() >= self.module.len()
                    && eq(&full[full.len() - self.module.len()..], &self.module);
                let dir = krate
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .replace('-', "_");
                suffix
                    || self
                        .module
                        .split_first()
                        .is_some_and(|(c, rest)| *c == dir && eq(full, rest))
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct RefHit {
    pub path: String,
    /// `(line, trimmed line text)` for each line with the identifier token.
    pub lines: Vec<(u32, String)>,
}

/// Files whose identifier set contains `ident`, with the lines where it occurs as an
/// identifier token. These are syntactic candidates: names are not resolved.
pub fn refs<S: ObjectSource>(
    ix: &mut Index<S>,
    tree: &str,
    ident: &str,
) -> io::Result<Vec<RefHit>> {
    let ident = ident.trim_start_matches("r#");
    let mut hits = Vec::new();
    for (path, blob) in ix.files(tree)? {
        if !ix.outline(&blob)?.mentions(ident) {
            continue;
        }
        let bytes = ix.source.blob(&blob)?;
        let text = String::from_utf8_lossy(&bytes);
        let all: Vec<&str> = text.lines().collect();
        let lines = outline::ident_lines(&bytes, ident)
            .into_iter()
            .map(|l| {
                (
                    l,
                    all.get(l as usize - 1).map_or("", |s| s.trim()).to_string(),
                )
            })
            .collect();
        hits.push(RefHit { path, lines });
    }
    Ok(hits)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Added,
    Removed,
    Modified,
    /// Same blob at a new path.
    Renamed {
        from: String,
    },
}

#[derive(Clone, Debug)]
pub enum Change {
    Added(Item),
    Removed(Item),
    Changed {
        old: Item,
        new: Item,
        signature: bool,
        body: bool,
        attrs: bool,
    },
    UseAdded(UseEdge),
    UseRemoved(UseEdge),
}

#[derive(Clone, Debug)]
pub struct FileDiff {
    pub path: String,
    pub status: FileStatus,
    pub changes: Vec<Change>,
    /// Blob id of an added or removed file, used to detect renames.
    pub blob: Option<ObjectId>,
}

#[derive(Clone, Debug, Default)]
pub struct ItemDiff {
    pub files: Vec<FileDiff>,
    /// Symbol tree nodes read on either side. Subtrees with equal digests are never read.
    pub nodes_read: u64,
    /// Outlines compared or listed.
    pub outlines_read: u64,
}

/// Items added, removed or changed between two trees, grouped by file.
pub fn item_diff<S: ObjectSource>(ix: &mut Index<S>, from: &str, to: &str) -> io::Result<ItemDiff> {
    let mut d = ItemDiff::default();
    diff_trees(ix, from, to, "", &mut d)?;

    // A removed file and an added file with the same blob are a rename without item changes.
    let mut removed: BTreeMap<ObjectId, usize> = BTreeMap::new();
    for (i, f) in d.files.iter().enumerate() {
        if let (FileStatus::Removed, Some(blob)) = (&f.status, &f.blob) {
            removed.entry(blob.clone()).or_insert(i);
        }
    }
    let mut renamed = BTreeSet::new();
    for i in 0..d.files.len() {
        if d.files[i].status == FileStatus::Added
            && let Some(&j) = d.files[i].blob.as_ref().and_then(|b| removed.get(b))
            && renamed.insert(j)
        {
            d.files[i].status = FileStatus::Renamed {
                from: d.files[j].path.clone(),
            };
            d.files[i].changes.clear();
        }
    }
    d.files = std::mem::take(&mut d.files)
        .into_iter()
        .enumerate()
        .filter_map(|(i, f)| (!renamed.contains(&i)).then_some(f))
        .collect();
    Ok(d)
}

fn diff_trees<S: ObjectSource>(
    ix: &mut Index<S>,
    a: &str,
    b: &str,
    prefix: &str,
    d: &mut ItemDiff,
) -> io::Result<()> {
    let mut entries: BTreeMap<String, (Option<Entry>, Option<Entry>)> = BTreeMap::new();
    d.nodes_read += 2;
    for e in ix.node(a)?.entries {
        let slot = entries.entry(e.name.clone()).or_default();
        slot.0 = Some(e);
    }
    for e in ix.node(b)?.entries {
        let slot = entries.entry(e.name.clone()).or_default();
        slot.1 = Some(e);
    }
    for (name, pair) in entries {
        let path = join(prefix, &name);
        match pair {
            (Some(x), Some(y)) if x.digest == y.digest => {}
            (Some(x), Some(y)) if x.kind == EntryKind::Tree && y.kind == EntryKind::Tree => {
                diff_trees(ix, &x.id, &y.id, &path, d)?;
            }
            (Some(x), Some(y)) if x.kind == EntryKind::Blob && y.kind == EntryKind::Blob => {
                d.outlines_read += 2;
                let old = ix.outline(&x.id)?;
                let new = ix.outline(&y.id)?;
                let changes = diff_outlines(&old, &new);
                if !changes.is_empty() {
                    d.files.push(FileDiff {
                        path,
                        status: FileStatus::Modified,
                        changes,
                        blob: None,
                    });
                }
            }
            (x, y) => {
                if let Some(x) = x {
                    side(ix, &x, &path, FileStatus::Removed, d)?;
                }
                if let Some(y) = y {
                    side(ix, &y, &path, FileStatus::Added, d)?;
                }
            }
        }
    }
    Ok(())
}

/// Lists every item under an entry that exists on one side only.
fn side<S: ObjectSource>(
    ix: &mut Index<S>,
    e: &Entry,
    path: &str,
    status: FileStatus,
    d: &mut ItemDiff,
) -> io::Result<()> {
    let files = match e.kind {
        EntryKind::Blob => vec![(path.to_string(), e.id.clone())],
        EntryKind::Tree => ix
            .files(&e.id)?
            .into_iter()
            .map(|(p, id)| (join(path, &p), id))
            .collect(),
    };
    for (path, blob) in files {
        d.outlines_read += 1;
        let o = ix.outline(&blob)?;
        let empty = Outline::default();
        let changes = match status {
            FileStatus::Added => diff_outlines(&empty, &o),
            _ => diff_outlines(&o, &empty),
        };
        d.files.push(FileDiff {
            path,
            status: status.clone(),
            changes,
            blob: Some(blob),
        });
    }
    Ok(())
}

/// Item and use-edge changes between two outlines of one file. Items match by container,
/// kind, name and occurrence index, so moving an item inside a file is not a change, and a
/// rename is a removal plus an addition.
pub fn diff_outlines(old: &Outline, new: &Outline) -> Vec<Change> {
    let index = |o: &Outline| -> BTreeMap<(Vec<String>, Kind, String, usize), Item> {
        let mut seen: BTreeMap<(Vec<String>, Kind, String), usize> = BTreeMap::new();
        let mut map = BTreeMap::new();
        for it in o.items.iter().filter(|it| it.kind != Kind::Use) {
            let n = seen
                .entry((it.container.clone(), it.kind, it.name.clone()))
                .or_default();
            map.insert(
                (it.container.clone(), it.kind, it.name.clone(), *n),
                it.clone(),
            );
            *n += 1;
        }
        map
    };
    let (mut a, b) = (index(old), index(new));
    // Groups in order: use edges removed, use edges added, items removed (by old line), items
    // added and items changed (by new line).
    let mut out: Vec<(u8, u32, Change)> = Vec::new();
    for (key, new) in b {
        match a.remove(&key) {
            None => out.push((3, new.line, Change::Added(new))),
            Some(old) => {
                let signature = old.signature != new.signature;
                let body = old.body_hash != new.body_hash;
                let attrs = old.attr_hash != new.attr_hash;
                if signature || body || attrs {
                    out.push((
                        4,
                        new.line,
                        Change::Changed {
                            old,
                            new,
                            signature,
                            body,
                            attrs,
                        },
                    ));
                }
            }
        }
    }
    for (_, old) in a {
        out.push((2, old.line, Change::Removed(old)));
    }
    let key = |u: &UseEdge| (u.container.clone(), u.path.clone(), u.alias.clone(), u.glob);
    let old_uses: BTreeMap<_, &UseEdge> = old.uses.iter().map(|u| (key(u), u)).collect();
    let new_uses: BTreeMap<_, &UseEdge> = new.uses.iter().map(|u| (key(u), u)).collect();
    for (k, u) in &old_uses {
        if !new_uses.contains_key(k) {
            out.push((0, u.line, Change::UseRemoved((*u).clone())));
        }
    }
    for (k, u) in &new_uses {
        if !old_uses.contains_key(k) {
            out.push((1, u.line, Change::UseAdded((*u).clone())));
        }
    }
    out.sort_by_key(|(group, line, _)| (*group, *line));
    out.into_iter().map(|(_, _, c)| c).collect()
}

/// Maps a file path to `(crate dir, module path)` by the usual layout: the crate is the
/// directory above the last `src/`, `lib.rs`, `main.rs` and `mod.rs` name their directory's
/// module, and other files name a submodule.
pub fn module_path(file: &str) -> (String, Vec<String>) {
    let parts: Vec<&str> = file.split('/').collect();
    let (krate, rest) = match parts.iter().rposition(|p| *p == "src") {
        Some(i) => (parts[..i].join("/"), &parts[i + 1..]),
        None => (
            parts[..parts.len() - 1].join("/"),
            &parts[parts.len() - 1..],
        ),
    };
    let mut module: Vec<String> = rest.iter().map(|s| s.to_string()).collect();
    if let Some(last) = module.pop() {
        let stem = last.strip_suffix(".rs").unwrap_or(&last);
        let root = module.is_empty() && matches!(stem, "lib" | "main");
        if stem != "mod" && !root {
            module.push(stem.to_string());
        }
    }
    (krate, module)
}

/// The name a container segment contributes to a path: `Foo` for `Foo<T>` and for
/// `<Foo<T> as Trait>`, and the last segment of a qualified type.
fn segment_key(seg: &str) -> &str {
    let ty = seg
        .strip_prefix('<')
        .and_then(|s| s.split(" as ").next())
        .unwrap_or(seg);
    let ty = ty.split('<').next().unwrap_or(ty);
    ty.rsplit("::").next().unwrap_or(ty).trim()
}

fn is_subsequence(needle: &str, hay: &str) -> bool {
    let mut it = hay.chars();
    needle.chars().all(|c| it.any(|h| h == c))
}
