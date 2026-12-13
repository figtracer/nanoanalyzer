//! `swarm`: what N branches off one base change, item by item, and where they collide.
//!
//! The command goes through five states, each a type: [`Refs`] (as given), [`Resolved`]
//! (commits and merge bases), [`Diffed`] (one `item-diff` per branch, as sorted rows),
//! [`Joined`] (collisions) and [`Report`] (merge order and rebases). Only the step from
//! `Resolved` to `Diffed` reads the store; the others work on sorted slices.

use std::io;

use crate::{
    impact::Side,
    outline::{self, Item, Kind},
    query::{self, Change, FileDiff, FileStatus},
    source::{GitSource, ObjectId, ObjectSource},
    symtree::Index,
};

/// Bits of [`Key::what`]: what a branch did to an item.
pub const SIGNATURE: u8 = 1;
pub const BODY: u8 = 2;
pub const ATTRS: u8 = 4;
pub const ADDED: u8 = 8;
pub const REMOVED: u8 = 16;
/// Set with `ADDED` on the item's new place and with `REMOVED` on its old one.
pub const MOVED: u8 = 32;

/// Where a touched item sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// Directly in a file's module.
    File,
    /// Inside an impl, trait or inline module.
    Item,
    /// A `use` edge: its container is the `use` group of its module.
    Use,
}

/// One branch's change to one item: a fixed-size row. Rows sort by item, then branch.
/// Row `i` is pushed with key `i`, so keys and rows are one to one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Touch {
    /// The first 8 bytes of the BLAKE3 hash of the item's long id ([`Key::id`]).
    pub item: u64,
    pub branch: u16,
    /// The same hash of the container's long id.
    pub container: u64,
    /// Index into [`Diffed::keys`].
    pub key: u32,
}

/// What the output shows of a touched item. One per row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    /// `crate dir::module::Container::name#kind`, from the base-side path for an item that
    /// exists at the base, else from the branch-side path. Generic arguments are dropped.
    pub id: String,
    /// The long id of the container: the module, the impl, trait or inline module, or the
    /// `use` group.
    pub container: String,
    /// The item's container inside its file, as written: `Foo<T>`, `<Foo as Tr>` or
    /// `tests`. Empty in the file's module.
    pub within: String,
    pub scope: Scope,
    /// The file, base side for an item that exists at the base.
    pub path: String,
    /// The line, branch side unless the item was removed.
    pub line: u32,
    /// An item kind, `use`, `toplevel`, or `file` for a file that the branch added or removed.
    pub kind: &'static str,
    /// What the branch did: [`SIGNATURE`], [`BODY`], [`ATTRS`], [`ADDED`], [`REMOVED`] and
    /// [`MOVED`] bits.
    pub what: u8,
    /// The qualified name, the `use` path, or the file-level label.
    pub name: String,
    /// The first 4 bytes of the BLAKE3 hash of the item's signature and body on the branch,
    /// or zero for a removed item.
    pub digest: [u8; 4],
}

impl Key {
    /// The short id: the first 10 hex digits of the BLAKE3 hash of the long id.
    pub fn short_id(&self) -> String {
        crate::symtree::hex(&blake3::hash(self.id.as_bytes()).as_bytes()[..5])
    }
}

/// An identifier inside an item that a branch added or changed. Rows sort by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mention {
    pub name: u64,
    pub branch: u16,
    pub key: u32,
}

/// A branch: its head and where it left the base.
#[derive(Clone, Debug)]
pub struct Branch {
    pub name: String,
    pub head: ObjectId,
    /// The merge base of the head with the base revision.
    pub merge_base: ObjectId,
}

/// The arguments: a base revision and the branch revisions.
pub struct Refs {
    pub base: String,
    pub refs: Vec<String>,
}

pub struct Resolved {
    pub branches: Vec<Branch>,
}

pub struct Diffed {
    pub branches: Vec<Branch>,
    /// Sorted by item, then branch.
    pub rows: Vec<Touch>,
    pub keys: Vec<Key>,
    /// Sorted by name, branch and key.
    pub mentions: Vec<Mention>,
    pub nodes_read: u64,
    pub outlines_read: u64,
    pub blobs_read: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    /// Both branches change the same item.
    SameItem,
    /// Both branches change items of the same container, and one of them an item that the
    /// other does not touch. One per container and pair of branches.
    SameContainer,
    /// `a` changes or removes the signature of an item, and `b` adds or changes an item that
    /// names it, where the resolver does not bind that name to another item.
    Semantic,
}

/// Two branches that meet. For `SameItem` and `SameContainer`, `a < b`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Collision {
    pub class: Class,
    pub a: u16,
    pub b: u16,
    /// The rows' keys: the item each branch touched.
    pub key_a: u32,
    pub key_b: u32,
}

pub struct Joined {
    pub diffed: Diffed,
    /// Sorted.
    pub collisions: Vec<Collision>,
    /// The semantic collisions that [`Joined::confirm`] dropped.
    pub unconfirmed: u64,
}

/// A branch that has to be rebased onto another after that one lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rebase {
    pub branch: u16,
    pub onto: u16,
    /// Bit `1 << Class as u8` for each class of collision between the two.
    pub classes: u8,
}

pub struct Report {
    pub joined: Joined,
    /// Branch indices in the suggested merge order.
    pub order: Vec<u16>,
    /// Sorted by the position of `branch` in `order`, then of `onto`.
    pub rebases: Vec<Rebase>,
}

impl Refs {
    /// Resolves each branch to its head commit and its merge base with the base. A ref named
    /// twice is one branch, at its first place.
    pub fn resolve(mut self, git: &GitSource) -> io::Result<Resolved> {
        // Each ref by its full name where it has one: `x` and `refs/heads/x` are one ref.
        let mut seen: Vec<(String, usize)> = Vec::new();
        for (i, r) in self.refs.iter().enumerate() {
            seen.push((git.full_ref_name(r)?.unwrap_or_else(|| r.clone()), i));
        }
        seen.sort_unstable();
        seen.dedup_by(|x, y| x.0 == y.0);
        let mut keep: Vec<usize> = seen.into_iter().map(|(_, i)| i).collect();
        keep.sort_unstable();
        self.refs = keep
            .into_iter()
            .map(|i| std::mem::take(&mut self.refs[i]))
            .collect();
        let base = git.resolve_commit(&self.base)?;
        let branches = self
            .refs
            .into_iter()
            .map(|name| {
                let head = git.resolve_commit(&name)?;
                let merge_base = git.merge_base(&base, &head)?.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("`{name}` has no common history with `{}`", self.base),
                    )
                })?;
                Ok(Branch {
                    name,
                    head,
                    merge_base,
                })
            })
            .collect::<io::Result<_>>()?;
        Ok(Resolved { branches })
    }
}

impl Resolved {
    /// Runs `item-diff` from each branch's merge base to its head, and turns the changes into
    /// rows. `trees` resolves a commit to its root tree.
    pub fn diff<S: ObjectSource>(
        self,
        ix: &mut Index<S>,
        trees: impl Fn(&str) -> io::Result<ObjectId>,
    ) -> io::Result<Diffed> {
        let mut d = Diffed {
            branches: Vec::new(),
            rows: Vec::new(),
            keys: Vec::new(),
            mentions: Vec::new(),
            nodes_read: 0,
            outlines_read: 0,
            blobs_read: 0,
        };
        for (b, branch) in self.branches.iter().enumerate() {
            let (from, to) = (trees(&branch.merge_base)?, trees(&branch.head)?);
            ix.derive(&from)?;
            ix.derive(&to)?;
            let diff = query::item_diff(ix, &from, &to)?;
            d.nodes_read += diff.nodes_read;
            d.outlines_read += diff.outlines_read;
            for f in &diff.files {
                let spans = file_rows(f, b as u16, &mut d.rows, &mut d.keys);
                mentions(ix, &to, &f.path, b as u16, &spans, &mut d)?;
            }
        }
        d.branches = self.branches;
        d.rows.sort_unstable();
        d.mentions.sort_unstable();
        d.mentions.dedup();
        Ok(d)
    }
}

/// The byte span of an item that a branch added or changed, in the branch's file, with its
/// row's key.
struct Span {
    key: u32,
    start: u32,
    end: u32,
}

/// Pushes the rows of one file of a branch's diff, and returns the spans of the items added
/// or changed on the branch. Impls, traits and modules have no span: theirs would hold their
/// items, which have rows of their own.
fn file_rows(f: &FileDiff, branch: u16, rows: &mut Vec<Touch>, keys: &mut Vec<Key>) -> Vec<Span> {
    let old_path = match &f.status {
        FileStatus::Renamed { from, .. } => from.as_str(),
        _ => f.path.as_str(),
    };
    let mut spans = Vec::new();
    let mut push = |mut key: Key, what: u8, new: Option<&Item>| {
        key.what = what;
        let k = keys.len() as u32;
        if let Some(it) = new.filter(|it| !matches!(it.kind, Kind::Impl | Kind::Trait | Kind::Mod))
        {
            spans.push(Span {
                key: k,
                start: it.start,
                end: it.end,
            });
        }
        rows.push(Touch {
            item: id_hash(&key.id),
            branch,
            container: id_hash(&key.container),
            key: k,
        });
        keys.push(key);
    };
    // A file added or removed as a whole is an item too: two branches that add one path
    // collide even with different items, and a removal meets every change in the file,
    // including its `use` edges, which an added or removed file counts instead of listing.
    let whole = match f.status {
        FileStatus::Added => Some(ADDED),
        FileStatus::Removed => Some(REMOVED),
        _ => None,
    };
    if let Some(what) = whole {
        let container = container_id(&f.path, &[]);
        push(
            Key {
                id: format!("{container}#file"),
                container,
                within: String::new(),
                scope: Scope::File,
                path: f.path.clone(),
                line: 0,
                kind: "file",
                what: 0,
                name: f.path.clone(),
                digest: [0; 4],
            },
            what,
            None,
        );
    }
    for c in &f.changes {
        match c {
            Change::Added(it) => push(item_key(&f.path, it, true), ADDED, Some(it)),
            Change::Removed(it) => push(item_key(old_path, it, false), REMOVED, None),
            Change::Changed {
                old,
                new,
                signature,
                body,
                attrs,
            } => {
                let mut key = item_key(old_path, old, false);
                (key.line, key.digest) = (new.line, digest(new));
                push(key, flags(*signature, *body, *attrs), Some(new));
            }
            Change::Moved {
                from,
                old,
                new,
                signature,
                attrs,
            } => {
                push(item_key(from, old, false), REMOVED | MOVED, None);
                push(
                    item_key(&f.path, new, true),
                    ADDED | MOVED | flags(*signature, false, *attrs),
                    Some(new),
                );
            }
            Change::UseAdded(u) | Change::UseRemoved(u) | Change::UseChanged { new: u, .. } => {
                let (path, what) = match c {
                    Change::UseAdded(_) => (f.path.as_str(), ADDED),
                    Change::UseRemoved(_) => (old_path, REMOVED),
                    Change::UseChanged {
                        signature, attrs, ..
                    } => (old_path, flags(*signature, false, *attrs)),
                    _ => unreachable!("matched above"),
                };
                let group = format!("{}#use", container_id(path, &u.container));
                let mut name = u.path.clone();
                if u.glob {
                    name.push_str("::*");
                }
                if let Some(a) = &u.alias {
                    name.push_str(" as ");
                    name.push_str(a);
                }
                let digest = hash4(&[u.vis.as_bytes(), &u.attr_hash]);
                push(
                    Key {
                        id: format!("{group}::{name}"),
                        container: group,
                        within: u.container.join("::"),
                        scope: Scope::Use,
                        path: path.to_string(),
                        line: u.line,
                        kind: "use",
                        what: 0,
                        name,
                        digest,
                    },
                    what,
                    None,
                );
            }
            Change::TopLevelAdded(t)
            | Change::TopLevelRemoved(t)
            | Change::TopLevelChanged { new: t, .. } => {
                let (path, what) = match c {
                    Change::TopLevelAdded(_) => (f.path.as_str(), ADDED),
                    Change::TopLevelRemoved(_) => (old_path, REMOVED),
                    _ => (old_path, BODY),
                };
                let container = container_id(path, &[]);
                push(
                    Key {
                        id: format!("{container}::{}#toplevel", t.label),
                        container,
                        within: String::new(),
                        scope: Scope::File,
                        path: path.to_string(),
                        line: t.line,
                        kind: "toplevel",
                        what: 0,
                        name: t.label.clone(),
                        digest: hash4(&[&t.hash]),
                    },
                    what,
                    None,
                );
            }
        }
    }
    spans
}

/// Pushes the identifiers inside the spans of one file of a branch, one mention each.
fn mentions<S: ObjectSource>(
    ix: &mut Index<S>,
    tree: &str,
    path: &str,
    branch: u16,
    spans: &[Span],
    d: &mut Diffed,
) -> io::Result<()> {
    if spans.is_empty() {
        return Ok(());
    }
    let Some(blob) = ix.find_file(tree, path)? else {
        return Ok(());
    };
    d.blobs_read += 1;
    let bytes = ix.blob(&blob)?;
    let text = String::from_utf8_lossy(&bytes);
    let tokens = outline::ident_tokens(&text);
    for s in spans {
        let from = tokens.partition_point(|(o, _)| *o < s.start);
        for (_, name) in tokens[from..].iter().take_while(|(o, _)| *o < s.end) {
            d.mentions.push(Mention {
                name: id_hash(name),
                branch,
                key: s.key,
            });
        }
    }
    Ok(())
}

impl Diffed {
    /// The mentions of other branches that may use the item of `key`, a signature change or
    /// removal of `branch`, by its name. An associated item also needs its type or trait in
    /// the user, or the user must sit in an impl of it. The other branch's own change to the
    /// same item is a same-item collision instead.
    fn users_by_name(&self, branch: u16, key: u32) -> impl Iterator<Item = &Mention> {
        let key = &self.keys[key as usize];
        let h = id_hash(unqualified(&key.name));
        let own = owners(key);
        let from = self.mentions.partition_point(|m| m.name < h);
        self.mentions[from..]
            .iter()
            .take_while(move |m| m.name == h)
            .filter(move |m| {
                let user = &self.keys[m.key as usize];
                let owned = |o: &str| {
                    self.mentions
                        .binary_search(&Mention {
                            name: id_hash(o),
                            ..**m
                        })
                        .is_ok()
                        || owners(user).contains(&Some(o))
                };
                m.branch != branch
                    && user.id != key.id
                    && (own == [None, None] || own.iter().flatten().any(|o| owned(o)))
            })
    }

    /// Finds the collisions: a run of rows with one item and two branches is a same-item
    /// collision, a run with one container a same-container one, and a signature change whose
    /// name another branch's mentions hold a semantic one. Each is a scan of sorted rows.
    pub fn join(self) -> Joined {
        let mut out = Vec::new();
        // Same item: rows sorted by (item, branch).
        for run in self.rows.chunk_by(|x, y| x.item == y.item) {
            for (i, x) in run.iter().enumerate() {
                for y in run[i + 1..].iter().filter(|y| y.branch != x.branch) {
                    out.push(Collision {
                        class: Class::SameItem,
                        a: x.branch,
                        b: y.branch,
                        key_a: x.key,
                        key_b: y.key,
                    });
                }
            }
        }
        // Same container: the same rows sorted by (container, branch, item).
        let mut by_container: Vec<(u64, u16, u64, u32)> = self
            .rows
            .iter()
            .map(|t| (t.container, t.branch, t.item, t.key))
            .collect();
        by_container.sort_unstable();
        for run in by_container.chunk_by(|x, y| x.0 == y.0) {
            let branches: Vec<&[(u64, u16, u64, u32)]> = run.chunk_by(|x, y| x.1 == y.1).collect();
            for (i, xs) in branches.iter().enumerate() {
                for ys in &branches[i + 1..] {
                    // An item of one branch that the other does not touch. Without one, the
                    // two meet only on shared items: same-item collisions.
                    let only = |a: &[(u64, u16, u64, u32)], b: &[(u64, u16, u64, u32)]| {
                        a.iter()
                            .find(|x| b.binary_search_by_key(&x.2, |y| y.2).is_err())
                            .map(|x| x.3)
                    };
                    let (ox, oy) = (only(xs, ys), only(ys, xs));
                    if ox.is_none() && oy.is_none() {
                        continue;
                    }
                    out.push(Collision {
                        class: Class::SameContainer,
                        a: xs[0].1,
                        b: ys[0].1,
                        key_a: ox.unwrap_or(xs[0].3),
                        key_b: oy.unwrap_or(ys[0].3),
                    });
                }
            }
        }
        // A removed file: every other branch's change at that path, from rows sorted by
        // (path, branch).
        let mut by_path: Vec<(u64, u16, u32)> = self
            .rows
            .iter()
            .map(|t| (id_hash(&self.keys[t.key as usize].path), t.branch, t.key))
            .collect();
        by_path.sort_unstable();
        for t in &self.rows {
            let key = &self.keys[t.key as usize];
            if key.kind != "file" || key.what & REMOVED == 0 {
                continue;
            }
            let h = id_hash(&key.path);
            let from = by_path.partition_point(|x| x.0 < h);
            let run = by_path[from..].iter().take_while(|x| x.0 == h);
            for (_, branch, k) in run.filter(|x| x.1 != t.branch) {
                let ((a, key_a), (b, key_b)) = if t.branch < *branch {
                    ((t.branch, t.key), (*branch, *k))
                } else {
                    ((*branch, *k), (t.branch, t.key))
                };
                out.push(Collision {
                    class: Class::SameItem,
                    a,
                    b,
                    key_a,
                    key_b,
                });
            }
        }
        // Semantic: each signature change or removal, by its name, against the mentions.
        for t in &self.rows {
            if !changes_signature(&self.keys[t.key as usize]) {
                continue;
            }
            for m in self.users_by_name(t.branch, t.key) {
                out.push(Collision {
                    class: Class::Semantic,
                    a: t.branch,
                    b: m.branch,
                    key_a: t.key,
                    key_b: m.key,
                });
            }
        }
        out.sort_unstable();
        // One same-item collision per item and pair of branches, and one semantic collision
        // per changed item and pair: the first item that names it.
        out.dedup_by(|x, y| {
            let id = |k: u32| &self.keys[k as usize].id;
            (x.class, x.a, x.b) == (y.class, y.a, y.b)
                && match x.class {
                    // A removed file is one item on its side whatever the other side touched.
                    Class::SameItem => id(x.key_a) == id(y.key_a) || id(x.key_b) == id(y.key_b),
                    Class::SameContainer => false,
                    Class::Semantic => x.key_a == y.key_a,
                }
        });
        Joined {
            diffed: self,
            collisions: out,
            unconfirmed: 0,
        }
    }
}

impl Joined {
    /// Keeps a semantic collision only if, on the head of its branch `b`, an item that `b`
    /// added or changed uses the item of `a` in one step of `impact`: a token that resolves
    /// to it or may name it. What cannot be found on the head is kept. Before the
    /// collisions are cut to one per item and pair, as [`Diffed::join`] does, every user
    /// by name is tried.
    pub fn confirm<S: ObjectSource>(
        mut self,
        ix: &mut Index<S>,
        trees: impl Fn(&str) -> io::Result<ObjectId>,
    ) -> io::Result<Joined> {
        let d = &self.diffed;
        let mut heads: Vec<Option<Side>> = d.branches.iter().map(|_| None).collect();
        let mut kept = Vec::with_capacity(self.collisions.len());
        for c in std::mem::take(&mut self.collisions) {
            if c.class != Class::Semantic {
                kept.push(c);
                continue;
            }
            let b = usize::from(c.b);
            if heads[b].is_none() {
                heads[b] = Some(Side::load(ix, &trees(&d.branches[b].head)?)?);
            }
            let head = heads[b].as_ref().expect("loaded");
            let key = &d.keys[c.key_a as usize];
            let mut users: Vec<u32> = Vec::new();
            let targets = head.units_named(&key.path, unqualified(&key.name));
            for &t in &targets {
                users.extend(head.users(t));
            }
            users.sort_unstable();
            users.dedup();
            let mut by_name = d.users_by_name(c.a, c.key_a).filter(|m| m.branch == c.b);
            let found = by_name.find(|m| {
                let user = &d.keys[m.key as usize];
                let mine = head.units_at_line(&user.path, user.line);
                targets.is_empty()
                    || mine.is_empty()
                    || users
                        .iter()
                        .any(|&u| mine.iter().any(|&o| head.within(u, o)))
            });
            match found {
                Some(m) => kept.push(Collision { key_b: m.key, ..c }),
                None => self.unconfirmed += 1,
            }
        }
        kept.sort_unstable();
        kept.dedup_by(|x, y| {
            x.class == Class::Semantic
                && (x.class, x.a, x.b, x.key_a) == (y.class, y.a, y.b, y.key_a)
        });
        self.collisions = kept;
        Ok(self)
    }

    /// Orders the branches for merging and names the rebases. A branch that changes a
    /// signature lands before the branches that collide with it; then branches with
    /// collisions, then disjoint ones, each in the order given. Where the edges form a cycle,
    /// the first branch of that order breaks it.
    pub fn report(self) -> Report {
        let n = self.diffed.branches.len();
        let mut signs = vec![false; n];
        for t in &self.diffed.rows {
            if changes_signature(&self.diffed.keys[t.key as usize]) {
                signs[usize::from(t.branch)] = true;
            }
        }
        let mut collides = vec![false; n];
        // "Lands before" edges, sorted and unique.
        let mut before: Vec<(u16, u16)> = Vec::new();
        for c in &self.collisions {
            collides[usize::from(c.a)] = true;
            collides[usize::from(c.b)] = true;
            let keys = &self.diffed.keys;
            let (sa, sb) = (
                changes_signature(&keys[c.key_a as usize]),
                changes_signature(&keys[c.key_b as usize]),
            );
            if c.class == Class::Semantic || (sa && !sb) {
                before.push((c.a, c.b));
            } else if sb && !sa {
                before.push((c.b, c.a));
            }
        }
        before.sort_unstable();
        before.dedup();
        let tier = |b: usize| match (signs[b] && collides[b], collides[b]) {
            (true, _) => 0u8,
            (false, true) => 1,
            (false, false) => 2,
        };
        let mut waiting = vec![0u32; n];
        for &(_, b) in &before {
            waiting[usize::from(b)] += 1;
        }
        let mut done = vec![false; n];
        let mut order = Vec::with_capacity(n);
        while order.len() < n {
            let next = (0..n)
                .filter(|&b| !done[b])
                .min_by_key(|&b| (waiting[b] > 0, tier(b), b))
                .expect("a branch is left");
            done[next] = true;
            order.push(next as u16);
            for &(_, b) in before.iter().filter(|(a, _)| usize::from(*a) == next) {
                waiting[usize::from(b)] = waiting[usize::from(b)].saturating_sub(1);
            }
        }
        let mut position = vec![0usize; n];
        for (i, &b) in order.iter().enumerate() {
            position[usize::from(b)] = i;
        }
        let mut rebases: Vec<Rebase> = Vec::new();
        for c in &self.collisions {
            let (branch, onto) = if position[usize::from(c.a)] < position[usize::from(c.b)] {
                (c.b, c.a)
            } else {
                (c.a, c.b)
            };
            rebases.push(Rebase {
                branch,
                onto,
                classes: 1 << c.class as u8,
            });
        }
        rebases.sort_unstable_by_key(|r| {
            (
                position[usize::from(r.branch)],
                position[usize::from(r.onto)],
            )
        });
        rebases.dedup_by(|x, y| {
            let same = (x.branch, x.onto) == (y.branch, y.onto);
            if same {
                y.classes |= x.classes;
            }
            same
        });
        Report {
            joined: self,
            order,
            rebases,
        }
    }
}

/// Whether a row changes or removes the signature of a named item, which other code can
/// name. Moves keep the item, and `use`, file-level code and impls have no name to call.
fn changes_signature(key: &Key) -> bool {
    key.what & (SIGNATURE | REMOVED) != 0
        && key.what & MOVED == 0
        && !matches!(key.kind, "use" | "toplevel" | "impl" | "file")
}

/// The type and the trait that own an associated item, from the last segment of its
/// container: `Foo` for `Foo<T>`, `Foo` and `Tr` for `<Foo<T> as a::Tr<U>>`.
fn owners(key: &Key) -> [Option<&str>; 2] {
    if key.scope != Scope::Item {
        return [None, None];
    }
    let segs = query::split_path(&key.within);
    let seg = segs.last().copied().unwrap_or("");
    let seg = match seg.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        Some(inner) => inner,
        None => seg,
    };
    match seg.split_once(" as ") {
        Some((ty, tr)) => [Some(type_name(ty)), Some(type_name(tr))],
        None => [Some(type_name(seg)), None],
    }
}

/// The last name of a path without generic arguments: `Tr` for `a::Tr<U>`.
fn type_name(s: &str) -> &str {
    let s = s.split('<').next().unwrap_or(s);
    s.rsplit("::").next().unwrap_or(s).trim()
}

/// The bits for a changed item.
fn flags(signature: bool, body: bool, attrs: bool) -> u8 {
    (u8::from(signature) * SIGNATURE) | (u8::from(body) * BODY) | (u8::from(attrs) * ATTRS)
}

/// The key of an item at `path`. `exists_at_branch` picks the line and digest of the item
/// on the branch side; otherwise the item was removed and has no digest.
fn item_key(path: &str, it: &Item, exists_at_branch: bool) -> Key {
    let container = container_id(path, &it.container);
    let scope = if it.container.is_empty() {
        Scope::File
    } else {
        Scope::Item
    };
    Key {
        id: format!(
            "{container}::{}#{}",
            query::strip_generics(&it.name),
            it.kind.as_str()
        ),
        container,
        within: it.container.join("::"),
        scope,
        path: path.to_string(),
        line: it.line,
        kind: it.kind.as_str(),
        what: 0,
        name: it.qualified_name(),
        digest: if exists_at_branch { digest(it) } else { [0; 4] },
    }
}

/// `crate dir::module::Container`: the crate directory (`crate` for the root), the module
/// path from the file path, then the item's container without generic arguments.
fn container_id(path: &str, container: &[String]) -> String {
    let (krate, module) = query::module_path(path);
    let mut s = if krate.is_empty() {
        "crate".to_string()
    } else {
        krate
    };
    for seg in module
        .iter()
        .cloned()
        .chain(container.iter().map(|c| query::strip_generics(c)))
    {
        s.push_str("::");
        s.push_str(&seg);
    }
    s
}

/// The last segment of a qualified name: `f` for `Foo::f`.
fn unqualified(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

fn digest(it: &Item) -> [u8; 4] {
    hash4(&[it.signature.as_bytes(), &it.body_hash])
}

fn hash4(parts: &[&[u8]]) -> [u8; 4] {
    let mut h = blake3::Hasher::new();
    for p in parts {
        h.update(&(p.len() as u64).to_le_bytes());
        h.update(p);
    }
    h.finalize().as_bytes()[..4].try_into().expect("4 bytes")
}

/// The first 8 bytes of the BLAKE3 hash of a long id or a name.
pub fn id_hash(s: &str) -> u64 {
    u64::from_le_bytes(
        blake3::hash(s.as_bytes()).as_bytes()[..8]
            .try_into()
            .expect("8 bytes"),
    )
}
