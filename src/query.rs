//! Queries over a derived symbol tree.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap},
    io,
};

use crate::{
    outline::{self, IdentUse, Item, Kind, Outline, TopLevel, UseEdge},
    source::{EntryKind, ObjectId, ObjectSource, TreeEntry},
    symtree::{Index, deeper, indexed, join, name_hash},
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
    let files = ix.files(tree)?;
    ix.prefetch_outlines(&files.iter().map(|(_, b)| b.clone()).collect::<Vec<_>>())?;
    for (path, blob) in files {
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
    /// The item is a field or variant, or an associated item of a type or trait. False for an
    /// item of a module or of a function body, which is used by its bare name.
    pub member: bool,
}

/// Definitions named by `name`, which may be qualified (`a::b::Name`). With `from`, the `use`
/// edges of that file rank the candidates. The resolution is heuristic: it maps file paths to
/// module paths by the `src/` layout and follows neither re-exports nor macros. A raw
/// identifier matches with or without its `r#` prefix.
pub fn defs<S: ObjectSource>(
    ix: &mut Index<S>,
    tree: &str,
    name: &str,
    from: Option<&str>,
) -> io::Result<Vec<DefHit>> {
    // Qualifier segments name their type: `Wrap` for `Wrap<T>` and `<Wrap as Default>`, so
    // the qualified names that `defs` prints work as queries.
    let segs: Vec<&str> = split_path(name)
        .into_iter()
        .map(|s| unraw(segment_key(s)))
        .collect();
    let Some((&last, qualifier)) = segs.split_last() else {
        return Ok(Vec::new());
    };
    // `Self::x` names an associated item of some type; with `from`, of a type that the file
    // implements.
    let self_path = qualifier.first() == Some(&"Self");
    let qualifier: Vec<&str> = qualifier
        .iter()
        .copied()
        .filter(|s| !matches!(*s, "crate" | "self" | "super" | "Self"))
        .collect();

    let mut targets = Vec::new();
    // Names that the `from` file imports by a non-glob `use`, as the file sees them.
    let mut imported: BTreeSet<String> = BTreeSet::new();
    // Types and traits that the `from` file implements or declares items of.
    let mut self_types: BTreeSet<String> = BTreeSet::new();
    let from_crate = from.map(|f| module_path(f).0);
    if let Some(from) = from
        && let Some(blob) = ix.find_file(tree, from)?
    {
        let (krate, module) = module_path(from);
        let outline = ix.outline(&blob)?;
        for it in &outline.items {
            self_types.extend(owner_types(it).map(str::to_string));
        }
        for u in outline.uses {
            let path: Vec<&str> = u.path.split("::").map(unraw).collect();
            let leaf = path.last().copied().unwrap_or_default();
            if !u.glob {
                imported.insert(u.alias.as_deref().map_or(leaf, unraw).to_string());
            }
            if !u.glob && u.alias.as_deref().map_or(leaf, unraw) != last {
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
                // Since edition 2018 a path can start with a module that the file declares
                // in the same scope, as in `mod net; use net::Config;`.
                first
                    if outline
                        .mods
                        .iter()
                        .any(|m| m.container == u.container && unraw(&m.name) == first) =>
                {
                    (true, base, &path[..])
                }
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

    // The name itself, and the original names that `use a::B as Name` imports.
    let mut wanted: Vec<&str> = vec![last];
    wanted.extend(targets.iter().map(|t| t.name.as_str()));
    wanted.sort_unstable();
    wanted.dedup();
    let hashes: Vec<u64> = wanted.iter().map(|n| name_hash(n)).collect();

    let mut hits = Vec::new();
    let files = ix.files_where(tree, |e| hashes.iter().any(|&h| e.defs.contains(h)))?;
    ix.prefetch_outlines(&files.iter().map(|(_, b)| b.clone()).collect::<Vec<_>>())?;
    for (path, blob) in files {
        let (krate, module) = module_path(&path);
        let outline = ix.outline(&blob)?;
        let defs = outline
            .defs
            .iter()
            .filter(|d| wanted.contains(&unraw(&d.name)))
            .map(|d| (d.to_item(), true));
        let items = outline
            .items
            .iter()
            .filter(|it| wanted.contains(&unraw(&it.name)))
            .map(|it| (it.clone(), false));
        let candidates: Vec<(Item, bool)> = items.chain(defs).collect();
        for (item, inner) in candidates {
            let item_name = unraw(&item.name);
            if !wanted.contains(&item_name) || matches!(item.kind, Kind::Use | Kind::Impl) {
                continue;
            }
            let member = owner_types(&item).next().is_some()
                && !in_module_or_body(&outline, &item.container);
            // `Self::x` names an associated item, not an item of a module or a body.
            if self_path && !member {
                continue;
            }
            // Within a rank: an item of a trait impl after the trait's own item and inherent
            // items, because it implements a name that the trait declares; a field after the
            // others when the name is a path, because a path cannot name a field; and an item
            // inside a body last, because only that body sees it.
            let demote = match item.kind {
                Kind::Field if self_path || !qualifier.is_empty() => 2,
                Kind::Field | Kind::Variant => 0,
                _ if inner => 3,
                _ if item.container.last().is_some_and(|c| c.contains(" as ")) => 1,
                _ => 0,
            };
            let full: Vec<&str> = module
                .iter()
                .map(String::as_str)
                .chain(item.container.iter().map(|s| unraw(segment_key(s))))
                .collect();
            // In a trait impl, the trait also qualifies: `Default::default` finds
            // `<Wrap as Default>::default`.
            let by_trait = || {
                let tr = item
                    .container
                    .last()
                    .and_then(|c| c.strip_prefix('<')?.strip_suffix('>')?.split_once(" as "))
                    .map(|(_, tr)| unraw(segment_key(tr.trim_start_matches('!'))));
                tr.is_some_and(|tr| {
                    let mut f = full.clone();
                    f.pop();
                    f.push(tr);
                    f.ends_with(&qualifier)
                })
            };
            if !qualifier.is_empty() && !full.ends_with(&qualifier) && !by_trait() {
                continue;
            }
            let by_use = targets.iter().find(|t| t.matches(&krate, &full, item_name));
            // An original name of a renaming import counts only where the import points.
            if item_name != last && by_use.is_none() {
                continue;
            }
            // A file that declares `mod x` and imports another `x`, as in
            // `mod x; pub use x::x;`, uses the module only as a path prefix, so the import
            // comes first.
            let shadowed = imported.contains(last) && item.kind == Kind::Mod;
            let (rank, reason) = if from == Some(path.as_str()) && !shadowed {
                (0, "same file")
            } else if let Some(t) = by_use {
                if t.krate.is_some() {
                    (1, "use in from file")
                } else {
                    (2, "use from other crate")
                }
            } else if self_path && owner_types(&item).any(|t| self_types.contains(t)) {
                (1, "Self type of from file")
            } else if !qualifier.is_empty() {
                (2, "path suffix")
            } else if targets
                .iter()
                .any(|t| t.matches_in_any_crate(&full, item_name))
            {
                (3, "use path in a crate of another name")
            } else if owner_types(&item).any(|t| imported.contains(t)) {
                (4, "member of an imported name")
            } else if from == Some(path.as_str()) {
                (5, "same file module, name imported")
            } else if from_crate.as_ref() == Some(&krate) {
                (6, "same crate")
            } else {
                (7, "name")
            };
            hits.push((
                demote,
                DefHit {
                    path: path.clone(),
                    item,
                    rank,
                    reason,
                    member,
                },
            ));
        }
    }
    hits.sort_by(|(da, a), (db, b)| {
        (a.rank, da, &a.path, a.item.line).cmp(&(b.rank, db, &b.path, b.item.line))
    });
    Ok(hits.into_iter().map(|(_, h)| h).collect())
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

impl UseTarget {
    /// Another crate's path whose module path after the crate name is the candidate's module
    /// path, from the crate root. The package name, which can differ from the crate dir name,
    /// is not in the outlines, so the crate name is not checked.
    fn matches_in_any_crate(&self, full: &[&str], name: &str) -> bool {
        self.name == name
            && self.krate.is_none()
            && self.module.split_first().is_some_and(|(_, rest)| {
                rest.len() == full.len() && rest.iter().zip(full).all(|(a, b)| a == b)
            })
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
///
/// A qualified `ident` such as `Type::name` keeps fewer lines: a path whose segment before
/// `name` is `Type`, or `Self` inside an item of `Type`; a method call or field access, which
/// cannot be resolved; and the definitions that `defs Type::name` finds. Other paths, other
/// `fn name` definitions and bare uses are dropped. Bare uses stay when `Type::name` is a field
/// or variant (struct literals, patterns), an item of a module (imported, then used bare), or
/// an item inside a function body (only used bare).
/// Every path stays when `Type` is a trait, because `T::name` with `T: Type` looks like any
/// other path, or when it is `crate`, `self` or `super`.
pub fn refs<S: ObjectSource>(
    ix: &mut Index<S>,
    tree: &str,
    ident: &str,
) -> io::Result<Vec<RefHit>> {
    let segs = split_path(ident);
    let Some((&last, qualifier)) = segs.split_last() else {
        return Ok(Vec::new());
    };
    let name = unraw(last);
    let filter = match qualifier.last() {
        Some(owner) => {
            let defs = defs(ix, tree, ident, None)?;
            let owner = unraw(segment_key(owner));
            let keyword = matches!(owner, "crate" | "self" | "super");
            let trait_owner = !keyword && query_defs_kind(ix, tree, owner, Kind::Trait)?;
            Some(QualifiedFilter {
                owner: owner.to_string(),
                any_path: keyword || trait_owner,
                // An item of a module is imported and used bare, and an item inside a body is
                // only used bare; so are fields and variants in literals and patterns.
                bare: defs
                    .iter()
                    .any(|d| matches!(d.item.kind, Kind::Field | Kind::Variant) || !d.member),
                sites: defs.into_iter().map(|d| (d.path, d.item.line)).collect(),
            })
        }
        None => None,
    };
    let h = name_hash(name);
    let mut files = Vec::new();
    let candidates = ix.files_where(tree, |e| e.idents.contains(h))?;
    ix.prefetch_outlines(
        &candidates
            .iter()
            .map(|(_, b)| b.clone())
            .collect::<Vec<_>>(),
    )?;
    for (path, blob) in candidates {
        let outline = ix.outline(&blob)?;
        if outline.mentions(name) {
            files.push((path, blob, outline));
        }
    }
    // The outlines can come from the store without their blobs being local, as when another
    // clone shares the store. A partial clone then fetches the blobs read below in one fetch.
    if ix.source.partial() {
        let mut blobs: Vec<ObjectId> = files.iter().map(|(_, b, _)| b.clone()).collect();
        blobs.sort_unstable();
        blobs.dedup();
        ix.source.prefetch(&[tree.to_string()], &blobs)?;
    }
    let mut hits = Vec::new();
    for (path, blob, outline) in files {
        let bytes = ix.blob(&blob)?;
        let lines = match &filter {
            None => outline::ident_lines(&bytes, name),
            Some(f) => {
                let mut lines: Vec<u32> = outline::ident_uses(&bytes, name)
                    .into_iter()
                    .filter(|(line, offset, how)| f.keeps(&path, &outline, *line, *offset, how))
                    .map(|(line, _, _)| line)
                    .collect();
                lines.dedup();
                lines
            }
        };
        if lines.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let all: Vec<&str> = text.lines().collect();
        let lines = lines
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

/// Which uses of `name` a qualified `refs Owner::name` keeps.
struct QualifiedFilter {
    /// The segment before the name, such as `Type` in `a::Type::name`.
    owner: String,
    /// The owner is a trait, so every path is kept: `T::name` with `T: Trait` cannot be told
    /// from another type's `Other::name`.
    any_path: bool,
    /// The name is a field, a variant, an item of a module or an item inside a function body,
    /// so bare uses are kept.
    bare: bool,
    /// `(path, line)` of each definition that `defs` finds for the qualified name.
    sites: BTreeSet<(String, u32)>,
}

impl QualifiedFilter {
    fn keeps(&self, path: &str, o: &Outline, line: u32, offset: u32, how: &IdentUse) -> bool {
        // A definition's line is its first token after attributes; the name follows within
        // two lines.
        let site =
            (line.saturating_sub(2)..=line).any(|l| self.sites.contains(&(path.to_string(), l)));
        match how {
            IdentUse::Path(seg) if seg == "Self" => {
                self.owner == "Self" || enclosing_owners(o, offset).iter().any(|t| *t == self.owner)
            }
            IdentUse::Path(seg) => self.any_path || *seg == self.owner,
            IdentUse::Member => true,
            IdentUse::FnName => site,
            IdentUse::Bare => site || self.bare,
        }
    }
}

/// Whether some item named `name` has kind `kind`.
fn query_defs_kind<S: ObjectSource>(
    ix: &mut Index<S>,
    tree: &str,
    name: &str,
    kind: Kind,
) -> io::Result<bool> {
    Ok(defs(ix, tree, name, None)?
        .iter()
        .any(|d| d.item.kind == kind))
}

/// The owners (see [`owner_types`]) of the innermost item around `offset` that has one, such
/// as the `impl` of a method.
fn enclosing_owners(o: &Outline, offset: u32) -> Vec<&str> {
    o.items
        .iter()
        .filter(|it| it.start <= offset && offset < it.end && owner_types(it).next().is_some())
        .max_by_key(|it| it.start)
        .map(|it| owner_types(it).collect())
        .unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Added,
    Removed,
    Modified,
    /// A removed file paired with an added file. `kept` is `None` for the same blob at a new
    /// path. Otherwise it is the percentage of the old file's items that the new file has,
    /// and the changes are the diff between the two files.
    Renamed {
        from: String,
        kept: Option<u8>,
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
    /// An item that left another file and arrived in this one with the same kind, container,
    /// name and body. `from` is the other file's old path. The flags say whether the
    /// signature or the attributes changed on the way.
    Moved {
        from: String,
        old: Item,
        new: Item,
        signature: bool,
        attrs: bool,
    },
    UseAdded(UseEdge),
    UseRemoved(UseEdge),
    /// A `use` edge whose path stays, with a new visibility (`signature`) or new attributes
    /// or doc comments (`attrs`), such as `use a::B` that became `pub use a::B`.
    UseChanged {
        old: UseEdge,
        new: UseEdge,
        signature: bool,
        attrs: bool,
    },
    TopLevelAdded(TopLevel),
    TopLevelRemoved(TopLevel),
    TopLevelChanged {
        old: TopLevel,
        new: TopLevel,
    },
}

#[derive(Clone, Debug)]
pub struct FileDiff {
    pub path: String,
    pub status: FileStatus,
    pub changes: Vec<Change>,
    /// The `use` edges of an added or removed file. They are counted, not listed in `changes`.
    pub uses: usize,
    /// A file-level macro call was added or changed, or a macro definition was added and the
    /// file calls it at file level or adds or changes a module, impl or trait, so the removed
    /// items of this file may now be generated by a macro.
    pub macros_changed: bool,
}

impl Change {
    /// The parts of a changed item that differ: `signature`, `body` and `attrs`, in that
    /// order. Empty for an added or removed item.
    pub fn parts(&self) -> Vec<&'static str> {
        let (signature, body, attrs) = match self {
            Change::Changed {
                signature,
                body,
                attrs,
                ..
            } => (signature, body, attrs),
            Change::Moved {
                signature, attrs, ..
            }
            | Change::UseChanged {
                signature, attrs, ..
            } => (signature, &false, attrs),
            _ => return Vec::new(),
        };
        [
            (*signature, "signature"),
            (*body, "body"),
            (*attrs, "attrs"),
        ]
        .into_iter()
        .filter_map(|(on, s)| on.then_some(s))
        .collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct ItemDiff {
    pub files: Vec<FileDiff>,
    /// Symbol tree nodes read on either side. Subtrees with equal digests are never read.
    pub nodes_read: u64,
    /// Outlines compared or listed.
    pub outlines_read: u64,
    /// The most pairs of a removed and an added file that the rename pairing held at once.
    pub rename_candidates: u64,
}

impl ItemDiff {
    /// `(added, removed, changed)`: item and file-level changes over all files. Use edges do
    /// not count.
    pub fn totals(&self) -> (usize, usize, usize) {
        let mut n = (0, 0, 0);
        for c in self.files.iter().flat_map(|f| &f.changes) {
            match c {
                Change::Added(_) | Change::TopLevelAdded(_) => n.0 += 1,
                Change::Removed(_) | Change::TopLevelRemoved(_) => n.1 += 1,
                Change::Changed { .. } | Change::TopLevelChanged { .. } => n.2 += 1,
                Change::Moved { .. }
                | Change::UseAdded(_)
                | Change::UseRemoved(_)
                | Change::UseChanged { .. } => {}
            }
        }
        n
    }

    /// Items moved between files, counted once each.
    pub fn moved(&self) -> usize {
        self.files
            .iter()
            .flat_map(|f| &f.changes)
            .filter(|c| matches!(c, Change::Moved { .. }))
            .count()
    }
}

/// A file that exists on one side of the diff only.
struct Side {
    path: String,
    blob: ObjectId,
    outline: Outline,
}

/// The smallest share of a removed file's items, in percent, that an added file must have for
/// the two to be paired as a rename. Below half, the files are more different than alike.
const RENAME_MIN_KEPT: usize = 50;

/// Items added, removed or changed between two trees, grouped by file and sorted by path
/// components.
pub fn item_diff<S: ObjectSource>(ix: &mut Index<S>, from: &str, to: &str) -> io::Result<ItemDiff> {
    ix.add_root(from);
    ix.add_root(to);
    let mut d = ItemDiff::default();
    let mut w = Walk::default();
    diff_trees(ix, from, to, "", &mut d, &mut w, 0)?;
    // Fetch (in a partial clone) and parse at once the outlines read below.
    let blobs: Vec<ObjectId> = w
        .modified
        .iter()
        .flat_map(|(_, a, b)| [a.clone(), b.clone()])
        .chain(w.removed.iter().chain(&w.added).map(|(_, b)| b.clone()))
        .collect();
    ix.prepare_outlines(&blobs)?;
    for (path, a, b) in w.modified {
        d.outlines_read += 2;
        let old = ix.outline_at(&a, &path)?;
        let new = ix.outline_at(&b, &path)?;
        let changes = diff_outlines(&old, &new);
        if !changes.is_empty() {
            d.files
                .push(file_diff(path, FileStatus::Modified, changes, &new));
        }
    }
    let removed = sides(ix, w.removed, &mut d)?;
    let added = sides(ix, w.added, &mut d)?;

    let (mut r_paired, mut a_paired) = (vec![false; removed.len()], vec![false; added.len()]);
    let (pairs, held) = pair_files(&removed, &added);
    d.rename_candidates = held;
    for (r, a, kept) in pairs {
        r_paired[r] = true;
        a_paired[a] = true;
        let (old, new) = (&removed[r], &added[a]);
        d.files.push(file_diff(
            new.path.clone(),
            FileStatus::Renamed {
                from: old.path.clone(),
                kept,
            },
            diff_outlines(&old.outline, &new.outline),
            &new.outline,
        ));
    }
    let empty = Outline::default();
    for (s, _) in removed.iter().zip(r_paired).filter(|(_, p)| !p) {
        d.files.push(file_diff(
            s.path.clone(),
            FileStatus::Removed,
            diff_outlines(&s.outline, &empty),
            &empty,
        ));
    }
    for (s, _) in added.iter().zip(a_paired).filter(|(_, p)| !p) {
        d.files.push(file_diff(
            s.path.clone(),
            FileStatus::Added,
            diff_outlines(&empty, &s.outline),
            &s.outline,
        ));
    }
    find_moves(&mut d.files);
    d.files
        .sort_by(|a, b| a.path.split('/').cmp(b.path.split('/')));
    Ok(d)
}

/// Turns an item removed from one file and an item added to another into one move, when
/// they have the same kind, container (generic arguments aside), name and body hash, and no
/// other removed or added item has that key. A module is never a move: its body hash leaves
/// out its items. A modified file left with no changes is dropped.
fn find_moves(files: &mut Vec<FileDiff>) {
    type Key = (Kind, Vec<String>, String, [u8; 16]);
    let key = |it: &Item| -> Key {
        let container = it.container.iter().map(|s| strip_generics(s)).collect();
        (it.kind, container, strip_generics(&it.name), it.body_hash)
    };
    let mut removed: BTreeMap<Key, Vec<(usize, usize)>> = BTreeMap::new();
    let mut added: BTreeMap<Key, Vec<(usize, usize)>> = BTreeMap::new();
    for (fi, f) in files.iter().enumerate() {
        for (ci, c) in f.changes.iter().enumerate() {
            match c {
                Change::Removed(it) if it.kind != Kind::Mod => {
                    removed.entry(key(it)).or_default().push((fi, ci))
                }
                Change::Added(it) if it.kind != Kind::Mod => {
                    added.entry(key(it)).or_default().push((fi, ci))
                }
                _ => {}
            }
        }
    }
    let mut dropped = BTreeSet::new();
    for (k, rs) in &removed {
        let (&[r], Some(&[a])) = (rs.as_slice(), added.get(k).map(Vec::as_slice)) else {
            continue;
        };
        if r.0 == a.0 {
            continue;
        }
        let (Change::Removed(old), Change::Added(new)) =
            (&files[r.0].changes[r.1], &files[a.0].changes[a.1])
        else {
            unreachable!("indexed above");
        };
        let from = match &files[r.0].status {
            FileStatus::Renamed { from, .. } => from.clone(),
            _ => files[r.0].path.clone(),
        };
        let moved = Change::Moved {
            from,
            signature: old.signature != new.signature,
            attrs: old.attr_hash != new.attr_hash,
            old: old.clone(),
            new: new.clone(),
        };
        files[a.0].changes[a.1] = moved;
        dropped.insert(r);
    }
    if dropped.is_empty() {
        return;
    }
    for (fi, f) in files.iter_mut().enumerate() {
        let mut ci = 0;
        f.changes.retain(|_| {
            ci += 1;
            !dropped.contains(&(fi, ci - 1))
        });
    }
    files.retain(|f| f.status != FileStatus::Modified || !f.changes.is_empty());
}

/// Pairs removed and added files as renames and returns `(removed, added, kept)`. Files with
/// the same blob pair first. Then a removed file pairs with the added file that has the
/// largest share of its `(container, kind, name)` item keys, if that share is at least
/// [`RENAME_MIN_KEPT`]. Each file pairs at most once. Also returns the most candidate pairs
/// held at once.
fn pair_files(removed: &[Side], added: &[Side]) -> (Vec<(usize, usize, Option<u8>)>, u64) {
    let mut pairs = Vec::new();
    let (mut r_used, mut a_used) = (vec![false; removed.len()], vec![false; added.len()]);
    let mut by_blob: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, s) in removed.iter().enumerate() {
        by_blob.entry(&s.blob).or_default().push(i);
    }
    for (a, s) in added.iter().enumerate() {
        if let Some(r) = by_blob
            .get(s.blob.as_str())
            .and_then(|rs| rs.iter().copied().find(|&r| !r_used[r]))
        {
            r_used[r] = true;
            a_used[a] = true;
            pairs.push((r, a, None));
        }
    }

    // Item keys interned as indices into one sorted list, so each file's keys are a sorted
    // slice of numbers.
    fn keys<'a>(sides: &'a [Side], used: &[bool]) -> Vec<Option<BTreeSet<ItemKey<'a>>>> {
        sides
            .iter()
            .zip(used)
            .map(|(s, &u)| (!u).then(|| item_keys(&s.outline)))
            .collect()
    }
    let (r_keys, a_keys) = (keys(removed, &r_used), keys(added, &a_used));
    let mut all: Vec<ItemKey> = r_keys
        .iter()
        .chain(&a_keys)
        .flatten()
        .flatten()
        .copied()
        .collect();
    all.sort_unstable();
    all.dedup();
    let intern = |sets: Vec<Option<BTreeSet<ItemKey>>>| -> Vec<Option<Vec<u32>>> {
        sets.into_iter()
            .map(|set| {
                set.map(|set| {
                    set.iter()
                        .map(|k| all.binary_search(k).expect("interned") as u32)
                        .collect()
                })
            })
            .collect()
    };
    let (r_ids, a_ids) = (intern(r_keys), intern(a_keys));
    let (renames, held) = greedy_renames(&r_ids, &a_ids, all.len());
    pairs.extend(renames.into_iter().map(|(r, a, kept)| (r, a, Some(kept))));
    (pairs, held)
}

/// Pairs removed with added files by their item keys: sorted key indices below `keys`, `None`
/// for a file that is already paired. Returns `(removed, added, kept percent)` and the most
/// candidate pairs held at once.
///
/// The result is the greedy pairing, best first by (kept percent, shared keys, removed,
/// added), that skips files already paired: a removed file keeps at least
/// [`RENAME_MIN_KEPT`] percent of its keys in the added one. Holding every candidate pair is
/// quadratic, since test programs that each hold only `fn main` all share it. So each removed
/// file keeps a list of its best candidates among the unpaired added files, at most
/// [`RENAME_LIST`], and a heap holds the head of each list. A head whose added file has paired
/// since moves to the next entry, and an exhausted list that was cut is computed again. The
/// heap's next valid head is always the greedy's next pair.
pub fn greedy_renames(
    removed: &[Option<Vec<u32>>],
    added: &[Option<Vec<u32>>],
    keys: usize,
) -> (Vec<(usize, usize, u8)>, u64) {
    let mut postings: Vec<Vec<u32>> = vec![Vec::new(); keys];
    for (a, ks) in added.iter().enumerate() {
        for &k in ks.iter().flatten() {
            postings[k as usize].push(a as u32);
        }
    }
    let mut a_used: Vec<bool> = added.iter().map(Option::is_none).collect();
    let mut shared = vec![0usize; added.len()];
    let mut touched = Vec::new();
    // The candidates of removed file `r` among the unpaired added files, best last, and
    // whether the list was cut.
    let mut list = |r: usize, own: &[u32], a_used: &[bool]| -> Candidates {
        for &k in own {
            for &a in &postings[k as usize] {
                let a = a as usize;
                if shared[a] == 0 {
                    touched.push(a);
                }
                shared[a] += 1;
            }
        }
        let mut c: Vec<Candidate> = Vec::new();
        for a in touched.drain(..) {
            let n = std::mem::take(&mut shared[a]);
            let kept = n * 100 / own.len();
            if kept >= RENAME_MIN_KEPT && !a_used[a] {
                c.push((Reverse(kept), Reverse(n), r, a));
            }
        }
        let cut = c.len() > RENAME_LIST;
        if cut {
            c.select_nth_unstable(RENAME_LIST);
            c.truncate(RENAME_LIST);
        }
        c.sort_unstable_by(|x, y| y.cmp(x));
        Candidates { best_last: c, cut }
    };
    let mut lists: Vec<Candidates> = Vec::with_capacity(removed.len());
    let mut heap = BinaryHeap::new();
    let mut held = 0u64;
    for (r, own) in removed.iter().enumerate() {
        let c = match own {
            Some(own) if !own.is_empty() => list(r, own, &a_used),
            _ => Candidates::default(),
        };
        held += c.best_last.len() as u64;
        if let Some(&head) = c.best_last.last() {
            heap.push(Reverse(head));
        }
        lists.push(c);
    }
    let mut most = held;
    let mut pairs = Vec::new();
    while let Some(Reverse((Reverse(kept), _, r, a))) = heap.pop() {
        let c = &mut lists[r];
        if !a_used[a] {
            a_used[a] = true;
            pairs.push((r, a, kept as u8));
            held -= c.best_last.len() as u64;
            *c = Candidates::default();
            continue;
        }
        while c.best_last.last().is_some_and(|&(_, _, _, a)| a_used[a]) {
            c.best_last.pop();
            held -= 1;
        }
        if c.best_last.is_empty() && c.cut {
            let own = removed[r]
                .as_deref()
                .expect("a listed removed file has keys");
            *c = list(r, own, &a_used);
            held += c.best_last.len() as u64;
            most = most.max(held);
        }
        if let Some(&head) = c.best_last.last() {
            heap.push(Reverse(head));
        }
    }
    (pairs, most)
}

/// A candidate rename: (kept percent, shared keys, removed, added), ordered best first.
type Candidate = (Reverse<usize>, Reverse<usize>, usize, usize);

/// The candidates of one removed file, best last, and whether more were left out.
#[derive(Default)]
struct Candidates {
    best_last: Vec<Candidate>,
    cut: bool,
}

/// The most candidates that a removed file keeps at once while files are paired as renames.
/// More are computed again when these are used up.
const RENAME_LIST: usize = 64;

type ItemKey<'a> = (&'a [String], Kind, &'a str);

/// The `(container, kind, name)` keys of a file's items, without `use` items.
fn item_keys(o: &Outline) -> BTreeSet<ItemKey<'_>> {
    o.items
        .iter()
        .filter(|it| it.kind != Kind::Use)
        .map(|it| (it.container.as_slice(), it.kind, it.name.as_str()))
        .collect()
}

/// Builds a file's diff from its changes and its new outline. An added or removed file counts
/// its `use` edges instead of listing them.
fn file_diff(
    path: String,
    status: FileStatus,
    mut changes: Vec<Change>,
    new: &Outline,
) -> FileDiff {
    let mut uses = 0;
    if matches!(status, FileStatus::Added | FileStatus::Removed) {
        changes.retain(|c| {
            let edge = matches!(c, Change::UseAdded(_) | Change::UseRemoved(_));
            uses += usize::from(edge);
            !edge
        });
    }
    // A new macro definition can generate items only through a call: one at file level, or
    // one in a module, impl or trait that was added or changed.
    let container_changed = changes.iter().any(|c| match c {
        Change::Added(it) | Change::Changed { new: it, .. } => {
            matches!(it.kind, Kind::Mod | Kind::Impl | Kind::Trait)
        }
        _ => false,
    });
    let macros_changed = changes.iter().any(|c| match c {
        Change::Added(it) if matches!(it.kind, Kind::MacroRules | Kind::Macro) => {
            let call = format!("{}!", it.name);
            container_changed || new.toplevel.iter().any(|t| t.label == call)
        }
        Change::TopLevelAdded(t) | Change::TopLevelChanged { new: t, .. } => t.is_macro_call(),
        _ => false,
    });
    FileDiff {
        path,
        status,
        changes,
        uses,
        macros_changed,
    }
}

/// The files that differ between two trees, in walk order: `(path, old blob, new blob)` of
/// each modified file, and `(path, blob)` of each file on one side only.
#[derive(Default)]
struct Walk {
    modified: Vec<(String, ObjectId, ObjectId)>,
    removed: Vec<(String, ObjectId)>,
    added: Vec<(String, ObjectId)>,
}

/// Walks two git trees and collects the `.rs` files whose blobs differ. Git ids are content
/// hashes, so a subtree with the same id on both sides is skipped unread. Reads trees, not
/// outlines, and derives nothing: the cost follows the change, also from an empty store.
fn diff_trees<S: ObjectSource>(
    ix: &mut Index<S>,
    a: &str,
    b: &str,
    prefix: &str,
    d: &mut ItemDiff,
    w: &mut Walk,
    depth: usize,
) -> io::Result<()> {
    let mut entries: BTreeMap<String, (Option<TreeEntry>, Option<TreeEntry>)> = BTreeMap::new();
    for e in tree(ix, a, d)? {
        let slot = entries.entry(e.name.clone()).or_default();
        slot.0 = Some(e);
    }
    for e in tree(ix, b, d)? {
        let slot = entries.entry(e.name.clone()).or_default();
        slot.1 = Some(e);
    }
    for (name, pair) in entries {
        let path = join(prefix, &name);
        match pair {
            (Some(x), Some(y)) if x.id == y.id && x.kind == y.kind => {}
            (Some(x), Some(y)) if x.kind == EntryKind::Tree && y.kind == EntryKind::Tree => {
                diff_trees(ix, &x.id, &y.id, &path, d, w, deeper(depth)?)?;
            }
            (Some(x), Some(y)) if x.kind == EntryKind::Blob && y.kind == EntryKind::Blob => {
                w.modified.push((path, x.id, y.id));
            }
            (x, y) => {
                if let Some(x) = x {
                    side(ix, &x, &path, &mut w.removed, d, depth)?;
                }
                if let Some(y) = y {
                    side(ix, &y, &path, &mut w.added, d, depth)?;
                }
            }
        }
    }
    Ok(())
}

/// The indexed entries of a git tree, counted in [`ItemDiff::nodes_read`].
fn tree<S: ObjectSource>(
    ix: &mut Index<S>,
    id: &str,
    d: &mut ItemDiff,
) -> io::Result<Vec<TreeEntry>> {
    d.nodes_read += 1;
    Ok(ix.source.tree(id)?.into_iter().filter(indexed).collect())
}

/// Collects every `.rs` file under an entry that exists on one side only.
fn side<S: ObjectSource>(
    ix: &mut Index<S>,
    e: &TreeEntry,
    path: &str,
    out: &mut Vec<(String, ObjectId)>,
    d: &mut ItemDiff,
    depth: usize,
) -> io::Result<()> {
    match e.kind {
        EntryKind::Blob => out.push((path.to_string(), e.id.clone())),
        EntryKind::Tree => {
            let below = deeper(depth)?;
            for c in tree(ix, &e.id, d)? {
                side(ix, &c, &join(path, &c.name), out, d, below)?;
            }
        }
    }
    Ok(())
}

/// Reads the outlines of files that exist on one side only.
fn sides<S: ObjectSource>(
    ix: &mut Index<S>,
    files: Vec<(String, ObjectId)>,
    d: &mut ItemDiff,
) -> io::Result<Vec<Side>> {
    files
        .into_iter()
        .map(|(path, blob)| {
            d.outlines_read += 1;
            let outline = ix.outline_at(&blob, &path)?;
            Ok(Side {
                path,
                blob,
                outline,
            })
        })
        .collect()
}

/// Item, file-level and use-edge changes between two outlines of one file. Items match by
/// container, kind and name, so moving an item inside a file is not a change, and a rename is
/// a removal plus an addition. Items that a local macro generates take part like written
/// ones, so an item moved into a macro call is not a removal. Items that share a key match by content first, then by order.
/// Items left over then match by the same key without generic arguments, so `impl Foo` and
/// `impl<T> Foo<T>` are one impl with a changed signature.
pub fn diff_outlines<'a>(old: &'a Outline, new: &'a Outline) -> Vec<Change> {
    // Groups in order: use edges removed, use edges added, use edges changed, items removed (by
    // old line), items added and items changed (by new line).
    let mut out: Vec<(u8, u32, Change)> = Vec::new();
    let mut changed = |o: &Item, n: &Item| {
        let signature = o.signature != n.signature;
        let body = o.body_hash != n.body_hash;
        let attrs = o.attr_hash != n.attr_hash;
        if signature || body || attrs {
            out.push((
                5,
                n.line,
                Change::Changed {
                    old: o.clone(),
                    new: n.clone(),
                    signature,
                    body,
                    attrs,
                },
            ));
        }
    };
    // Two impls of one type, or `#[cfg]` variants of a module, give their items the same
    // container path, and an item moved from one to the other changes its bounds or its cfg. So
    // items pair only when their containers are the same: paired with each other, or with the
    // same header (kind, name, signature and attributes) in the same container, as when an
    // impl is split in two. Containers pair first, by depth.
    let [old_items, new_items] =
        [old, new].map(|o| o.items.iter().chain(&o.generated).collect::<Vec<_>>());
    let [old_parents, new_parents] = [&old_items, &new_items].map(|items| parents(items));
    let mut ids = Containers::default();
    let mut old_ids = vec![0; old_items.len()];
    let mut new_ids = vec![0; new_items.len()];
    // The old partner of each new item.
    let mut partner: Vec<Option<usize>> = vec![None; new_items.len()];
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    let depths = old_items
        .iter()
        .chain(&new_items)
        .map(|it| it.container.len())
        .max()
        .unwrap_or(0);
    for depth in 0..=depths {
        let nodes = |items: &[&'a Item], parents: &[Option<usize>], ids: &[usize]| {
            items
                .iter()
                .enumerate()
                .filter(|(_, it)| it.kind != Kind::Use && it.container.len() == depth)
                .map(|(i, &item)| Node {
                    index: i,
                    item,
                    parent: Containers::of(depth, parents[i], ids),
                })
                .collect::<Vec<_>>()
        };
        let old_nodes = nodes(&old_items, &old_parents, &old_ids);
        let new_nodes = nodes(&new_items, &new_parents, &new_ids);
        let mut paired = |o: &Node, n: &Node| {
            changed(o.item, n.item);
            partner[n.index] = Some(o.index);
        };
        let exact = |n: &Node| {
            (
                n.parent,
                n.item.container.clone(),
                n.item.kind,
                n.item.name.clone(),
            )
        };
        let (old_left, new_left) = pair_groups(
            old_nodes.iter().collect(),
            new_nodes.iter().collect(),
            exact,
            NODE_PASSES,
            &mut paired,
        );
        let loose = |n: &Node| {
            let it = n.item;
            let container: Vec<String> = it.container.iter().map(|s| strip_generics(s)).collect();
            (n.parent, container, it.kind, strip_generics(&it.name))
        };
        let (old_left, new_left) = pair_groups(old_left, new_left, loose, NODE_PASSES, &mut paired);
        removed.extend(old_left.into_iter().map(|n| n.item));
        added.extend(new_left.into_iter().map(|n| n.item));
        for n in &old_nodes {
            old_ids[n.index] = ids.id(n.parent, n.item);
        }
        for n in &new_nodes {
            new_ids[n.index] = match partner[n.index] {
                Some(o) => old_ids[o],
                None => ids.id(n.parent, n.item),
            };
        }
    }
    for it in removed {
        out.push((3, it.line, Change::Removed(it.clone())));
    }
    for it in added {
        out.push((4, it.line, Change::Added(it.clone())));
    }

    let label = |t: &TopLevel| t.label.clone();
    let passes: &[fn(&TopLevel, &TopLevel) -> bool] = &[|a, b| a.hash == b.hash, |_, _| true];
    let (old_left, new_left) = pair_groups(
        old.toplevel.iter().collect(),
        new.toplevel.iter().collect(),
        label,
        passes,
        |o, n| {
            if o.hash != n.hash {
                out.push((
                    5,
                    n.line,
                    Change::TopLevelChanged {
                        old: o.clone(),
                        new: n.clone(),
                    },
                ));
            }
        },
    );
    for t in old_left {
        out.push((3, t.line, Change::TopLevelRemoved(t.clone())));
    }
    for t in new_left {
        out.push((4, t.line, Change::TopLevelAdded(t.clone())));
    }

    // Edges with the same path pair by visibility and attributes first, then by order, so
    // `#[cfg]` variants of one import pair with themselves. As items, they pair only when the
    // modules that hold them paired.
    let edges = |o: &'a Outline, items: &[&Item], parents: &[Option<usize>], ids: &[usize]| {
        let mut use_items: BTreeMap<(&[String], u32), usize> = BTreeMap::new();
        for (i, it) in items.iter().enumerate() {
            if it.kind == Kind::Use && !it.generated {
                use_items
                    .entry((it.container.as_slice(), it.line))
                    .or_insert(i);
            }
        }
        o.uses
            .iter()
            .map(|u| {
                let parent = use_items
                    .get(&(u.container.as_slice(), u.line))
                    .and_then(|&i| parents[i]);
                (Containers::of(u.container.len(), parent, ids), u)
            })
            .collect::<Vec<_>>()
    };
    let old_edges = edges(old, &old_items, &old_parents, &old_ids);
    let new_edges = edges(new, &new_items, &new_parents, &new_ids);
    type EdgeNode<'e> = (usize, &'e UseEdge);
    let key = |(p, u): &EdgeNode| {
        (
            *p,
            u.container.clone(),
            u.path.clone(),
            u.alias.clone(),
            u.glob,
        )
    };
    let passes: &[fn(&EdgeNode, &EdgeNode) -> bool] = &[
        |a, b| a.1.vis == b.1.vis && a.1.attr_hash == b.1.attr_hash,
        |_, _| true,
    ];
    let (old_left, new_left) = pair_groups(
        old_edges.iter().collect(),
        new_edges.iter().collect(),
        key,
        passes,
        |(_, o), (_, n)| {
            let signature = o.vis != n.vis;
            let attrs = o.attr_hash != n.attr_hash;
            if signature || attrs {
                out.push((
                    2,
                    n.line,
                    Change::UseChanged {
                        old: (*o).clone(),
                        new: (*n).clone(),
                        signature,
                        attrs,
                    },
                ));
            }
        },
    );
    for (_, u) in old_left {
        out.push((0, u.line, Change::UseRemoved((*u).clone())));
    }
    for (_, u) in new_left {
        out.push((1, u.line, Change::UseAdded((*u).clone())));
    }
    out.sort_by_key(|(group, line, _)| (*group, *line));
    out.into_iter().map(|(_, _, c)| c).collect()
}

/// An item of one side of a diff, with the id of the container that holds it.
struct Node<'a> {
    index: usize,
    item: &'a Item,
    parent: usize,
}

/// Ids of containers for [`diff_outlines`]: `0` for the file, `1` for a container not found,
/// and one id for each header (kind, name, signature and attributes) in a container. A new
/// container that paired takes the id of its old partner.
#[derive(Default)]
struct Containers {
    ids: BTreeMap<(usize, Kind, String, String, [u8; 16]), usize>,
}

impl Containers {
    /// The id of the container that holds an item at `depth`, given its parent's index.
    fn of(depth: usize, parent: Option<usize>, ids: &[usize]) -> usize {
        match parent {
            None if depth == 0 => 0,
            None => 1,
            Some(p) => ids[p],
        }
    }

    /// The id of `item` as a container inside the container `parent`.
    fn id(&mut self, parent: usize, item: &Item) -> usize {
        let next = self.ids.len() + 2;
        *self
            .ids
            .entry((
                parent,
                item.kind,
                item.name.clone(),
                item.signature.clone(),
                item.attr_hash,
            ))
            .or_insert(next)
    }
}

/// The index of the `mod`, `impl` or `trait` that holds each item of `items`, the written
/// items of an outline and then its generated ones. A written item is inside its container's
/// span. The items one macro call generates share the call's span and come in the order of
/// the expansion, containers first.
fn parents(items: &[&Item]) -> Vec<Option<usize>> {
    let holds = |it: &Item| matches!(it.kind, Kind::Mod | Kind::Impl | Kind::Trait);
    let fits = |c: &Item, it: &Item| {
        holds(c)
            && c.container.len() + 1 == it.container.len()
            && it.container.starts_with(&c.container)
    };
    let mut out = vec![None; items.len()];
    let mut open: Vec<usize> = Vec::new();
    let written: Vec<usize> = (0..items.len())
        .filter(|&i| !items[i].generated && holds(items[i]))
        .collect();
    let mut call = None;
    let mut generated: BTreeMap<usize, usize> = BTreeMap::new();
    for (i, &it) in items.iter().enumerate() {
        let depth = it.container.len();
        if !it.generated {
            while open.last().is_some_and(|&j| items[j].end <= it.start) {
                open.pop();
            }
            out[i] = open
                .last()
                .copied()
                .filter(|&j| depth > 0 && fits(items[j], it));
            if holds(it) {
                open.push(i);
            }
            continue;
        }
        if call != Some((it.start, it.end)) {
            call = Some((it.start, it.end));
            generated.clear();
        }
        out[i] = match depth.checked_sub(1) {
            None => None,
            Some(d) => generated
                .get(&d)
                .copied()
                .filter(|&j| fits(items[j], it))
                .or_else(|| {
                    // The innermost written container around the call.
                    written
                        .iter()
                        .copied()
                        .filter(|&j| {
                            items[j].start <= it.start
                                && it.end <= items[j].end
                                && fits(items[j], it)
                        })
                        .max_by_key(|&j| items[j].start)
                }),
        };
        if holds(it) {
            generated.retain(|&d, _| d < depth);
            generated.insert(depth, i);
        }
    }
    out
}

const NODE_PASSES: &[fn(&Node, &Node) -> bool] = &[
    |a, b| ITEM_PASSES[0](a.item, b.item),
    |a, b| ITEM_PASSES[1](a.item, b.item),
    |a, b| ITEM_PASSES[2](a.item, b.item),
    |a, b| ITEM_PASSES[3](a.item, b.item),
    |a, b| ITEM_PASSES[4](a.item, b.item),
];

/// How items that share a key are paired: same attributes, body and signature, then same
/// attributes and body, same attributes, same body, and last by order. So a `#[cfg]` variant
/// inserted before others of the same name does not shift them.
const ITEM_PASSES: &[fn(&Item, &Item) -> bool] = &[
    |a, b| a.attr_hash == b.attr_hash && a.body_hash == b.body_hash && a.signature == b.signature,
    |a, b| a.attr_hash == b.attr_hash && a.body_hash == b.body_hash,
    |a, b| a.attr_hash == b.attr_hash,
    |a, b| a.body_hash == b.body_hash,
    |_, _| true,
];

/// Groups old and new entries by `key` and pairs them inside each group. Each pass pairs every
/// unpaired old entry, in order, with the first unpaired new entry the pass accepts. Calls
/// `paired` for each pair, in group order, and returns the unpaired old and new entries.
fn pair_groups<'a, T, K: Ord>(
    old: Vec<&'a T>,
    new: Vec<&'a T>,
    key: impl Fn(&T) -> K,
    passes: &[fn(&T, &T) -> bool],
    mut paired: impl FnMut(&T, &T),
) -> (Vec<&'a T>, Vec<&'a T>) {
    let mut groups: BTreeMap<K, (Vec<&T>, Vec<Option<&T>>)> = BTreeMap::new();
    for t in old {
        groups.entry(key(t)).or_default().0.push(t);
    }
    for t in new {
        groups.entry(key(t)).or_default().1.push(Some(t));
    }
    let (mut old_left, mut new_left) = (Vec::new(), Vec::new());
    for (_, (olds, mut news)) in groups {
        let mut olds: Vec<Option<&T>> = olds.into_iter().map(Some).collect();
        for pass in passes {
            for o in olds.iter_mut() {
                let Some(ov) = *o else { continue };
                if let Some(n) = news.iter_mut().find(|n| n.is_some_and(|nv| pass(ov, nv))) {
                    paired(ov, n.take().expect("found"));
                    *o = None;
                }
            }
        }
        old_left.extend(olds.into_iter().flatten());
        new_left.extend(news.into_iter().flatten());
    }
    (old_left, new_left)
}

/// Drops generic arguments and lifetimes, for a matching key: `Foo<T>` becomes `Foo`,
/// `<Foo<T> as Tr<U>>` becomes `<Foo as Tr>`, and `&'a mut A` and `Tr + 'a` become `&mut A`
/// and `Tr`, as after clippy's `needless_lifetimes` fix. Spaces are dropped too.
pub fn strip_generics(s: &str) -> String {
    // A segment wrapped in `<` and `>` keeps them, and loses the generics inside. A loop, not
    // recursion, so that the depth of the wrapping needs no stack.
    let mut s = s;
    let mut wraps = 0;
    while let Some(inner) = s.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        s = inner;
        wraps += 1;
    }
    let mut out = "<".repeat(wraps);
    let mut depth = 0usize;
    let mut prev = ' ';
    let mut lifetime = false;
    for c in s.chars() {
        lifetime &= c.is_alphanumeric() || c == '_';
        match c {
            '<' => depth += 1,
            '>' if prev != '-' => depth = depth.saturating_sub(1),
            '\'' => {
                // `Tr + 'a`: the `+` goes with the lifetime.
                if depth == 0 && out.ends_with('+') {
                    out.pop();
                }
                lifetime = true;
            }
            _ if depth == 0 && !lifetime && !c.is_whitespace() => out.push(c),
            _ => {}
        }
        prev = c;
    }
    out.push_str(&">".repeat(wraps));
    out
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

/// The names that own an associated item, field or variant: `Foo` for `Foo<T>::x`, `Foo`
/// and `Tr` for `<Foo as Tr<U>>::x`. A container does not say whether a segment is a type or
/// an inline module, so a `fn` of `mod m { .. }` is owned by `m`.
fn owner_types(item: &Item) -> impl Iterator<Item = &str> {
    let owner = match item.kind {
        Kind::Fn | Kind::Const | Kind::Type | Kind::Field | Kind::Variant => item.container.last(),
        _ => None,
    };
    let (ty, tr) = match owner.map(String::as_str) {
        Some(seg) => match seg.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
            Some(inner) => match inner.split_once(" as ") {
                Some((ty, tr)) => (Some(ty), Some(tr.trim_start_matches('!'))),
                None => (Some(inner), None),
            },
            None => (Some(seg), None),
        },
        None => (None, None),
    };
    [ty, tr]
        .into_iter()
        .flatten()
        .map(|s| unraw(segment_key(s)))
}

/// Whether `container` ends in a module or in the body of a `fn`, `const` or `static` of the
/// outline, rather than in a type or trait. [`owner_types`] cannot tell them apart.
fn in_module_or_body(o: &Outline, container: &[String]) -> bool {
    let Some((last, prefix)) = container.split_last() else {
        return true;
    };
    // The body of a `const _`.
    last == "_"
        || o.items
            .iter()
            .map(|it| (it.kind, &it.name, &it.container))
            .chain(o.defs.iter().map(|d| (d.kind, &d.name, &d.container)))
            .any(|(kind, name, c)| {
                matches!(kind, Kind::Mod | Kind::Fn | Kind::Const | Kind::Static)
                    && name == last
                    && c.as_slice() == prefix
            })
}

/// The segments of a path, split at `::` outside angle brackets, without empty ones:
/// `<Foo as a::Tr>::x` is `<Foo as a::Tr>` and `x`.
pub fn split_path(path: &str) -> Vec<&str> {
    let mut segs = Vec::new();
    let (mut depth, mut start) = (0usize, 0);
    let b = path.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'<' => depth += 1,
            b'>' if i == 0 || b[i - 1] != b'-' => depth = depth.saturating_sub(1),
            b':' if depth == 0 && b.get(i + 1) == Some(&b':') => {
                segs.push(path[start..i].trim());
                i += 2;
                start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    segs.push(path[start..].trim());
    segs.retain(|s| !s.is_empty());
    segs
}

/// An identifier without its raw `r#` prefix.
fn unraw(s: &str) -> &str {
    s.strip_prefix("r#").unwrap_or(s)
}

fn is_subsequence(needle: &str, hay: &str) -> bool {
    let mut it = hay.chars();
    needle.chars().all(|c| it.any(|h| h == c))
}
