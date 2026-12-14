//! `impact` and `tests`: what a change can reach, and which tests to run for it.
//!
//! The command goes through five states, each a type: [`Range`] (two trees), [`Sides`] (the
//! item-diff, the changed paths, and both revisions loaded), [`Scoped`] (the changed units
//! of each side, and the changes that no unit holds), [`Cone`] (every unit that can reach a
//! changed one, with the step that takes it there) and [`Selection`] (the tests).
//!
//! The walk goes backward from the changed units over three kinds of edge:
//!
//! - a token that the resolver binds exactly: a certain edge to that definition;
//! - a token with no exact answer (an unknown site, or a name in the tokens of a macro or of
//!   an attribute): a possible edge to everything of that name;
//! - what runs without being named: the items of a trait impl from the types and traits of
//!   its header, and the items that a macro call may generate from what its tokens name.
//!
//! So an item is left out only if no chain of names leads from it to a change. What the
//! model does not hold (manifests, build scripts, other files, file-level code, procedural
//! macros) selects whole packages.

use std::{cell::OnceCell, io, mem::take};

use crate::{
    facts::{NONE, Recv},
    layout::{self, Crate, DepTarget, Layout, TargetKind},
    marks::{self, Class, Marks, Unit, UnitKind},
    outline::{Item, Kind, UseEdge},
    query::{self, Change, FileStatus, ItemDiff},
    resolve::{DefId, Outcome, Reason, World},
    source::{ObjectId, ObjectSource, PathChange, changed_paths},
    swarm::id_hash,
    symtree::Index,
};

/// What a changed `Cargo.lock` or `Cargo.toml` can change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildChange {
    /// Any build: a version does not parse, or the change is of another kind.
    Any,
    /// The builds of these packages of the repository, whose locked dependencies changed.
    Locked(Vec<String>),
    /// The builds of the packages that use these workspace dependencies; none if only keys
    /// that describe the package changed.
    Deps(Vec<String>),
}

/// The two trees to compare.
pub struct Range {
    pub from: ObjectId,
    pub to: ObjectId,
}

/// One revision, loaded: the resolver's world and the marks of every file.
pub struct Side {
    /// The tree it is of.
    pub tree: ObjectId,
    pub world: World,
    marks: Vec<Marks>,
    blob_of: Vec<u32>,
    /// The first global unit of each file, and after the last file the number of units.
    base: Vec<u32>,
    /// The file of each global unit.
    file_of: Vec<u32>,
    /// For each file, a class of the files whose items code in a file can name alike: the
    /// same crates and procedural macro package.
    file_class: Vec<u32>,
    /// `(hash of a name, file, symbol)` for each name in a file's marks, sorted: a lookup
    /// hashes no name again.
    by_name: Vec<(u64, u32, u32)>,
    /// `(hash of a name, global unit)`: what a use of the name may be a use of, sorted. A
    /// unit by its own name, an enum by its variants, a macro call by its tokens, a macro
    /// definition by the names that it declares.
    definers: Vec<(u64, u32)>,
    /// `(hash of an alias, hash of the name)` for each `use a::Name as Alias`, sorted.
    aliases: Vec<(u64, u64)>,
    /// The same pairs as `(name, alias)`, sorted.
    aliased: Vec<(u64, u64)>,
    /// `(file, module)` of each file's root module in each crate, sorted.
    roots: Vec<(u32, u32)>,
    /// For each crate, a row of bits: the crates whose items its code can name.
    sees: Vec<u64>,
    /// The same rows by dependencies only: a procedural macro's row has the crates that its
    /// own code can call, not those that the code it writes names.
    calls: Vec<u64>,
    /// `(hash of a name, global unit)` for each name in the code of a documentation file
    /// that a `#[doc = include_str!(..)]` unit reads, sorted.
    doc_names: Vec<(u64, u32)>,
    /// `(path, global unit)` of each such file, sorted.
    doc_paths: Vec<(String, u32)>,
    /// What the walks of this side have built: kept for the next walk.
    tables: Tables,
    /// The `#[doc = ..]` units whose file is not known: their code may name anything.
    open_docs: Vec<u32>,
    /// For each file, [`sees`] rows OR-ed over its crates, by name and by call, and a row
    /// with the bits of its own crates: `words` words each.
    file_sees: Vec<u64>,
    file_calls: Vec<u64>,
    file_crates: Vec<u64>,
    words: usize,
    /// For each file, the package of the procedural macro crates that hold it, or `NONE`.
    file_macro_package: Vec<u32>,
    /// What depends on this side alone, worked out on first use.
    memo: Memo,
}

/// `(crate, module path)` of each root module that holds a file.
type ModulePaths = Vec<(u32, Vec<String>)>;

/// Answers of a side that depend on it alone, each worked out on first use.
struct Memo {
    /// For each file, [`Side::module_paths`].
    modules: Vec<OnceCell<ModulePaths>>,
    /// For each file in no crate, [`Side::readers`].
    readers: Vec<OnceCell<Vec<u32>>>,
    /// For each unit, [`Side::macro_call`].
    macros: Vec<OnceCell<MacroTraits>>,
    /// For each unit, [`Side::unit_path`].
    paths: Vec<OnceCell<String>>,
}

/// The work of one walk, for `--stats`: plain counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Names whose uses were looked up.
    pub names: u64,
    /// Tokens looked at.
    pub tokens: u64,
    /// Sites resolved.
    pub sites: u64,
    /// Edges followed.
    pub edges: u64,
    /// Units expanded.
    pub units: u64,
    /// Uses of a name looked at for a unit expanded.
    pub uses: u64,
}

/// A use of a name: the unit that holds it and what it can be a use of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Occ {
    pred: u32,
    /// The offset of the token in its file.
    at: u32,
    target: Target,
    /// A name that the unit binds itself: not a use of what a macro call may declare.
    local: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// Exactly this unit.
    Unit(u32),
    /// Anything of the name.
    Wild(Reason),
    /// An item of this type, of a trait, or of an impl whose type is not known.
    WildIn(u32),
    /// A constant, a static, a unit struct or a variant: a name in a pattern.
    WildPat,
}

/// How a unit reaches the next one on its way to a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The unit is changed itself.
    Seed,
    /// A token at this offset resolves to the next unit.
    Exact(u32),
    /// A token at this offset has no exact answer and may name the next unit.
    Name(u32, Reason),
    /// The next unit is in a trait impl whose header names this one: code can call it
    /// without naming it.
    Implicit,
    /// The next unit is a macro call whose tokens name this one.
    Generated,
    /// The next unit is the impl or trait around this one.
    Inside,
    /// Foreign code can call the next unit by its exported name.
    Exported,
    /// The next unit is in a file that no crate holds, and a string of this one names the
    /// file: it compiles or reads it, as `trybuild` does.
    Reads,
    /// The next unit is in a procedural macro whose written code may name it, and this unit
    /// calls one of the package's macros.
    Expands,
}

/// How sure the walk is that a unit reaches a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    No,
    /// Some step is not exact.
    Possible,
    /// Every step is a resolved token or a change.
    Certain,
}

/// Why a unit is changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SeedWhy {
    Added,
    Removed,
    Changed,
    Moved,
    /// In a file that was added, removed or renamed.
    File,
    /// A `use` of its module changed, and the unit has the name.
    Import,
    /// A string of it names a part of a changed path that is not Rust code.
    Reads,
}

impl SeedWhy {
    pub fn as_str(self) -> &'static str {
        match self {
            SeedWhy::Added => "added",
            SeedWhy::Removed => "removed",
            SeedWhy::Changed => "changed",
            SeedWhy::Moved => "moved",
            SeedWhy::File => "file added, removed or renamed",
            SeedWhy::Import => "an import of its name changed",
            SeedWhy::Reads => "it names a changed file",
        }
    }
}

/// A change that no unit holds: it selects whole packages.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Widen {
    /// A manifest, a lockfile, a toolchain file or a cargo configuration.
    Manifest(String),
    /// A file that is not Rust code: a test may read it, a build script or `include!` use it.
    Other(String),
    /// A `.rs` file that is in no crate's module tree: an `include!`, a test's input.
    NoCrate(String),
    /// File-level code outside every item: an inner attribute, `extern crate`.
    TopLevel(String, String),
    /// A `#[cfg]` item whose attributes changed.
    Cfg(String),
    /// A change that reaches a procedural macro or a build script.
    Builds(String),
    /// A change that reaches code that runs without being named.
    Startup(String),
    /// A change that reaches a call of a macro that is not in the repository, or of one that
    /// builds names: it may declare items under names that are not written.
    Foreign(String),
}

impl Widen {
    /// The kind of change, for the census of `--stats`.
    pub fn cause(&self) -> &'static str {
        match self {
            Widen::Manifest(p) if p.ends_with("Cargo.lock") => "Cargo.lock",
            Widen::Manifest(_) => "manifest",
            Widen::Other(_) => "other file",
            Widen::NoCrate(_) => "file in no crate",
            Widen::TopLevel(..) => "file-level code",
            Widen::Cfg(_) => "cfg item",
            Widen::Builds(_) => "build script or procedural macro",
            Widen::Startup(_) => "runs unnamed",
            Widen::Foreign(_) => "macro of unwritten names",
        }
    }

    pub fn text(&self) -> String {
        match self {
            Widen::Manifest(p) => format!("{p} changed"),
            Widen::Other(p) => format!("{p} changed: not Rust code"),
            Widen::NoCrate(p) => format!("{p} changed: in no crate's module tree"),
            Widen::TopLevel(p, label) => format!("{p}: file-level `{label}` changed"),
            Widen::Cfg(item) => format!("{item}: attributes of a #[cfg] item changed"),
            Widen::Builds(item) => {
                format!("{item}: a procedural macro or a build script reaches a change")
            }
            Widen::Startup(item) => format!("{item}: runs without being named"),
            Widen::Foreign(item) => {
                format!("{item}: a macro may declare items under names that are not written")
            }
        }
    }
}

/// Which packages a [`Widen`] selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    /// Every package.
    All,
    /// The package and those that depend on it.
    Dependents(u32),
}

/// A unit of one side that is changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Seed {
    pub unit: u32,
    pub why: SeedWhy,
}

pub struct Sides {
    pub diff: ItemDiff,
    pub paths: Vec<PathChange>,
    /// What each changed `Cargo.lock` and `Cargo.toml` can change, by path.
    pub builds: Vec<(String, BuildChange)>,
    pub old: Side,
    pub new: Side,
}

pub struct Scoped {
    pub sides: Sides,
    /// Sorted by unit, one per unit.
    pub old_seeds: Vec<Seed>,
    pub new_seeds: Vec<Seed>,
    /// With the side that the package index is of: `true` for the new one.
    pub widened: Vec<(Widen, Reach, bool)>,
    /// The changes that act only when their code runs: per-test coverage can rule them out.
    pub softs: Vec<Soft>,
    /// `(unit, soft)` of each seed that only soft changes made, sorted, on each side.
    old_soft: Vec<(u32, u32)>,
    new_soft: Vec<(u32, u32)>,
}

/// A change of a function's body and nothing else, where the body acts only when it runs: no
/// `const fn`, no attribute macro, and no item inside but functions. A test that runs none of
/// its old code cannot see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Soft {
    pub old_path: String,
    pub old: Item,
    pub path: String,
    pub new: Item,
}

/// Flags of a unit or of a unit around it that make code act without running: generated,
/// linked or called from outside the crate's own code.
const NOT_SOFT: u16 =
    marks::ATTR_MACRO | marks::STARTUP | marks::NO_MANGLE | marks::FOREIGN | marks::PROC_MACRO;

/// What one side's walk reached: for each global unit, its level and its step to the next
/// unit on the way to a change.
pub struct Reached {
    pub level: Vec<Level>,
    pub next: Vec<u32>,
    pub step: Vec<Step>,
    pub counters: Counters,
}

pub struct Cone {
    pub scoped: Scoped,
    pub old: Reached,
    pub new: Reached,
}

impl Range {
    /// Runs the item-diff, lists the changed paths, and loads both revisions.
    pub fn load<S: ObjectSource>(self, ix: &mut Index<S>) -> io::Result<Sides> {
        self.load_with(ix, |ix, tree| Side::load(ix, tree))
    }

    /// [`Range::load`], with each side from `side`, which can hold loaded sides.
    pub fn load_with<S: ObjectSource>(
        self,
        ix: &mut Index<S>,
        mut side: impl FnMut(&mut Index<S>, &str) -> io::Result<Side>,
    ) -> io::Result<Sides> {
        let diff = query::item_diff(ix, &self.from, &self.to)?;
        let mut paths = Vec::new();
        changed_paths(
            &mut ix.source,
            Some(&self.from),
            Some(&self.to),
            "",
            0,
            &mut paths,
        )?;
        let mut builds = Vec::new();
        for p in &paths {
            let name = p.path.rsplit('/').next().unwrap_or(&p.path);
            let diff = match name {
                "Cargo.lock" => layout::lock_changed,
                "Cargo.toml" => layout::manifest_changed,
                _ => continue,
            };
            let mut text = |tree: &str| -> io::Result<Option<String>> {
                let blob = layout::blob_at(&mut ix.source, tree, &p.path)?;
                let bytes = blob.map(|b| ix.blob(&b)).transpose()?;
                Ok(bytes.map(|b| String::from_utf8_lossy(&b).into_owned()))
            };
            let (old, new) = (text(&self.from)?, text(&self.to)?);
            let change = match (name, diff(old.as_deref(), new.as_deref())) {
                (_, None) => BuildChange::Any,
                ("Cargo.lock", Some(names)) => BuildChange::Locked(names),
                (_, Some(names)) => BuildChange::Deps(names),
            };
            builds.push((p.path.clone(), change));
        }
        Ok(Sides {
            diff,
            paths,
            builds,
            old: side(ix, &self.from)?,
            new: side(ix, &self.to)?,
        })
    }
}

/// A build input of cargo: a change to it can change any build.
fn build_input(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let config =
        |dir: &str| path.starts_with(&format!("{dir}/")) || path.contains(&format!("/{dir}/"));
    config(".cargo")
        || config(".config")
        || matches!(
            name,
            "Cargo.toml" | "Cargo.lock" | "rust-toolchain" | "rust-toolchain.toml"
        )
}

/// A hidden file other than one under `.github/`: tools such as `.env` readers find those
/// without a name in the code.
fn hidden(path: &str) -> bool {
    !path.starts_with(".github/") && path.split('/').any(|c| c.starts_with('.'))
}

impl Side {
    pub fn load<S: ObjectSource>(ix: &mut Index<S>, tree: &str) -> io::Result<Side> {
        let world = World::build(ix, tree)?;
        Side::of_world(ix, tree, world)
    }

    /// [`Side::load`], with the world of `tree` already built.
    pub fn of_world<S: ObjectSource>(
        ix: &mut Index<S>,
        tree: &str,
        world: World,
    ) -> io::Result<Side> {
        let mut blobs: Vec<ObjectId> = world.files().iter().map(|f| f.blob.clone()).collect();
        blobs.sort_unstable();
        blobs.dedup();
        let marks = ix.marks(&blobs)?;
        let files = world.files();
        let blob_of: Vec<u32> = files
            .iter()
            .map(|f| blobs.binary_search(&f.blob).expect("listed") as u32)
            .collect();
        let mut side = Side {
            tree: tree.to_string(),
            world,
            marks,
            blob_of,
            base: Vec::new(),
            file_of: Vec::new(),
            file_class: Vec::new(),
            by_name: Vec::new(),
            definers: Vec::new(),
            aliases: Vec::new(),
            aliased: Vec::new(),
            roots: Vec::new(),
            sees: Vec::new(),
            calls: Vec::new(),
            doc_names: Vec::new(),
            doc_paths: Vec::new(),
            tables: Tables::default(),
            open_docs: Vec::new(),
            file_sees: Vec::new(),
            file_calls: Vec::new(),
            file_crates: Vec::new(),
            words: 0,
            file_macro_package: Vec::new(),
            memo: Memo {
                modules: Vec::new(),
                readers: Vec::new(),
                macros: Vec::new(),
                paths: Vec::new(),
            },
        };
        side.index();
        side.sees = sees(side.layout(), true);
        side.calls = sees(side.layout(), false);
        side.index_files();
        side.read_docs(ix, tree)?;
        Ok(side)
    }

    /// Reads the files of the `#[doc = include_str!(..)]` units: the names in their code make
    /// the unit a use, as those of a doc comment do. A unit whose file is not found may use
    /// anything.
    fn read_docs<S: ObjectSource>(&mut self, ix: &mut Index<S>, tree: &str) -> io::Result<()> {
        let (mut names, mut paths, mut open) = (Vec::new(), Vec::new(), Vec::new());
        let layout = self.layout();
        for (file, f) in self.world.files().iter().enumerate() {
            let m = self.marks(file as u32);
            let dir = f.path.rsplit_once('/').map_or("", |(d, _)| d);
            let docs = m.units.iter().enumerate();
            for (local, _) in docs.filter(|(_, u)| u.flags & marks::DOC_FILE != 0) {
                let unit = self.global(file as u32, local as u32);
                let known = m.doc_files.binary_search_by_key(&(local as u32), |d| d.0);
                let path = known.ok().and_then(|k| {
                    let rel = &m.doc_files[k].1;
                    match rel.strip_prefix('/') {
                        Some(rel) => {
                            let package = layout.package_of(&f.path)?;
                            layout::resolve_path(&layout.packages[package as usize].dir, rel)
                        }
                        None => layout::resolve_path(dir, rel),
                    }
                });
                let blob = match &path {
                    Some(p) => layout::blob_at(&mut ix.source, tree, p)?,
                    None => None,
                };
                let (Some(path), Some(blob)) = (path, blob) else {
                    open.push(unit);
                    continue;
                };
                let text = ix.blob(&blob)?;
                let code = marks::doc_file_names(&String::from_utf8_lossy(&text));
                names.extend(code.iter().map(|n| (id_hash(n), unit)));
                paths.push((path, unit));
            }
        }
        names.sort_unstable();
        names.dedup();
        paths.sort_unstable();
        (self.doc_names, self.doc_paths, self.open_docs) = (names, paths, open);
        Ok(())
    }

    /// The units in crates that may compile or read the `.rs` file `file`, which no crate
    /// holds: those whose strings name it, and tests and build scripts whose strings name a
    /// directory of it. As global units, sorted.
    fn readers(&self, file: u32) -> &[u32] {
        self.memo.readers[file as usize].get_or_init(|| self.find_readers(file))
    }

    fn find_readers(&self, file: u32) -> Vec<u32> {
        let path = &self.world.files()[file as usize].path;
        let layout = self.layout();
        let tests = |f: u32, unit: u32| {
            let build = |c: u32| layout.crates[c as usize].kind == TargetKind::Build;
            self.test_code(unit) || self.crates_of(f).any(build)
        };
        let by_dir = self
            .namers(path, true)
            .into_iter()
            .map(|(f, l)| (f, self.global(f, l)));
        let by_dir = by_dir.filter(|&(f, unit)| tests(f, unit));
        let by_name = self
            .namers(path, false)
            .into_iter()
            .map(|(f, l)| (f, self.global(f, l)));
        let in_crate = by_dir
            .chain(by_name)
            .filter(|&(f, _)| self.crates_of(f).next().is_some());
        let mut out: Vec<u32> = in_crate.map(|(_, unit)| unit).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The units whose strings name a part of `path`, as `(file, local unit)`: its file name,
    /// and with `dirs` a directory of it below its package's directory. A
    /// `#[doc = include_str!(..)]` of a known file names that file only.
    fn namers(&self, path: &str, dirs: bool) -> Vec<(u32, u32)> {
        let layout = self.layout();
        let dir = layout
            .package_of(path)
            .map_or("", |p| layout.packages[p as usize].dir.as_str());
        let rel = match dir {
            "" => path,
            dir => path
                .strip_prefix(dir)
                .map_or(path, |r| r.trim_start_matches('/')),
        };
        let parts: Vec<&str> = match dirs {
            true => rel.split('/').collect(),
            false => rel.rsplit('/').take(1).collect(),
        };
        let mut out = Vec::new();
        for file in 0..self.world.files().len() as u32 {
            let m = self.marks(file);
            for sym in parts.iter().filter_map(|part| m.sym(part)) {
                for at in m.strs_named(sym) {
                    let doc = m.units.iter().position(|u| {
                        u.flags & marks::DOC_FILE != 0 && u.start <= at && at < u.end
                    });
                    match doc.map(|d| d as u32) {
                        Some(d) if m.doc_files.binary_search_by_key(&d, |x| x.0).is_ok() => {}
                        Some(d) => out.push((file, d)),
                        None => out.push((file, m.unit_at(at))),
                    }
                }
            }
        }
        let from = self.doc_paths.partition_point(|d| d.0.as_str() < path);
        let docs = self.doc_paths[from..].iter().take_while(|d| d.0 == path);
        out.extend(docs.map(|d| self.place(d.1)));
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Builds the sorted tables of the side from its files.
    fn index(&mut self) {
        let files = self.world.files().len() as u32;
        let mut next = 0u32;
        for file in 0..files {
            self.base.push(next);
            let units = self.marks(file).units.len() as u32;
            next += units;
            self.file_of.extend((0..units).map(|_| file));
        }
        self.base.push(next);
        // A name is hashed once per distinct blob.
        let hashes: Vec<Vec<u64>> = self
            .marks
            .iter()
            .map(|m| m.names.iter().map(|n| id_hash(n)).collect())
            .collect();
        let (mut by_name, mut definers, mut aliases) = (Vec::new(), Vec::new(), Vec::new());
        for file in 0..files {
            let m = self.marks(file);
            let h = &hashes[self.blob_of[file as usize] as usize];
            let base = self.base[file as usize];
            by_name.extend(h.iter().enumerate().map(|(sym, &h)| (h, file, sym as u32)));
            for (i, u) in m.units.iter().enumerate() {
                let named = !matches!(
                    u.kind,
                    UnitKind::File | UnitKind::Impl | UnitKind::Doc | UnitKind::MacroCall
                );
                if named && u.name != NONE {
                    definers.push((h[u.name as usize], base + i as u32));
                }
            }
            definers.extend(m.variants.iter().map(|&(n, u)| (h[n as usize], base + u)));
            for t in &m.toks {
                if !declares(t) {
                    continue;
                }
                let unit = m.unit_at(t.at);
                let kind = m.units[unit as usize].kind;
                if kind == UnitKind::MacroCall
                    || (kind == UnitKind::MacroDef && t.flags & marks::DEFINES != 0)
                {
                    definers.push((h[t.name as usize], base + unit));
                }
            }
            let facts = self.world.facts(file);
            for u in &facts.uses {
                let last = facts.segs(u.path).last();
                if let Some(last) = last.filter(|l| u.name != NONE && l.name != u.name) {
                    aliases.push((id_hash(facts.name(u.name)), id_hash(facts.name(last.name))));
                }
            }
        }
        let modules = self.world.laid.modules.iter().enumerate();
        let roots = modules.filter(|(_, m)| m.scope == 0);
        self.roots = roots.map(|(i, m)| (m.file, i as u32)).collect();
        self.roots.sort_unstable();
        by_name.sort_unstable();
        definers.sort_unstable();
        definers.dedup();
        aliases.sort_unstable();
        aliases.dedup();
        self.aliased = aliases.iter().map(|&(a, n)| (n, a)).collect();
        self.aliased.sort_unstable();
        (self.by_name, self.definers, self.aliases) = (by_name, definers, aliases);
    }

    pub fn marks(&self, file: u32) -> &Marks {
        &self.marks[self.blob_of[file as usize] as usize]
    }

    pub fn layout(&self) -> &Layout {
        &self.world.laid.loaded.layout
    }

    pub fn units(&self) -> u32 {
        *self.base.last().expect("the end")
    }

    /// The file and the local index of a global unit.
    pub fn place(&self, unit: u32) -> (u32, u32) {
        let file = self.file_of[unit as usize];
        (file, unit - self.base[file as usize])
    }

    pub fn unit(&self, unit: u32) -> &Unit {
        let (file, local) = self.place(unit);
        &self.marks(file).units[local as usize]
    }

    /// The hash of a name of a file's marks.
    fn hash(&self, file: u32, sym: u32) -> u64 {
        id_hash(self.marks(file).name(sym))
    }

    pub fn global(&self, file: u32, local: u32) -> u32 {
        self.base[file as usize] + local
    }

    /// The unit that holds a definition: itself, or for a field or a variant, its type.
    fn unit_of(&self, id: DefId) -> u32 {
        let def = self.world.def(id);
        let m = self.marks(id.file);
        self.global(id.file, m.unit_at(m.offset(def.line, def.col)))
    }

    /// The crates whose module tree holds a file.
    pub fn crates_of(&self, file: u32) -> impl Iterator<Item = u32> + '_ {
        let from = self.roots.partition_point(|r| r.0 < file);
        self.roots[from..]
            .iter()
            .take_while(move |r| r.0 == file)
            .map(|r| self.world.laid.modules[r.1 as usize].krate)
    }

    /// Whether code in file `from` can name an item of file `to`: a crate of `from` is a
    /// crate of `to` or depends on one. A file in no crate can name anything.
    fn can_name(&self, from: u32, to: u32) -> bool {
        self.reaches(&self.file_sees, from, to)
    }

    /// Whether code in file `from` can call an item of file `to` when it runs: as
    /// [`Side::can_name`], but a procedural macro only by its dependencies.
    fn can_call(&self, from: u32, to: u32) -> bool {
        self.reaches(&self.file_calls, from, to)
    }

    /// Whether a crate of `from` has a crate of `to` in its row of `rows` (`file_sees` or
    /// `file_calls`).
    fn reaches(&self, rows: &[u64], from: u32, to: u32) -> bool {
        // Only the crate of a procedural macro names its items.
        let package = self.file_macro_package[to as usize];
        if package != NONE {
            return self.file_macro_package[from as usize] == package;
        }
        let w = self.words;
        let (from, to) = (from as usize * w, to as usize * w);
        let row = &rows[from..from + w];
        let mine = &self.file_crates[from..from + w];
        let theirs = &self.file_crates[to..to + w];
        let none = |r: &[u64]| r.iter().all(|&x| x == 0);
        none(mine) || none(theirs) || row.iter().zip(theirs).any(|(a, b)| a & b != 0)
    }

    /// The rows of [`Side::reaches`] and the procedural macro package of each file, and the
    /// empty memos.
    fn index_files(&mut self) {
        let files = self.world.files().len();
        let w = self.layout().crates.len().div_ceil(64);
        let (mut sees, mut calls, mut crates) =
            (vec![0; files * w], vec![0; files * w], vec![0; files * w]);
        let mut packages = Vec::with_capacity(files);
        for file in 0..files {
            for c in self.crates_of(file as u32) {
                let c = c as usize;
                crates[file * w + c / 64] |= 1 << (c % 64);
                for k in 0..w {
                    sees[file * w + k] |= self.sees[c * w + k];
                    calls[file * w + k] |= self.calls[c * w + k];
                }
            }
            packages.push(self.proc_macro_package(file as u32).unwrap_or(NONE));
        }
        let mut keys: Vec<(u32, &[u64], u32)> = (0..files)
            .map(|f| (packages[f], &crates[f * w..f * w + w], f as u32))
            .collect();
        keys.sort_unstable();
        let mut class = vec![0; files];
        let mut n = 0;
        for (k, key) in keys.iter().enumerate() {
            if k > 0 && (key.0, key.1) != (keys[k - 1].0, keys[k - 1].1) {
                n += 1;
            }
            class[key.2 as usize] = n;
        }
        self.file_class = class;
        (self.file_sees, self.file_calls, self.file_crates) = (sees, calls, crates);
        self.words = w;
        self.file_macro_package = packages;
        self.memo = Memo {
            modules: vec![OnceCell::new(); files],
            readers: vec![OnceCell::new(); files],
            macros: vec![OnceCell::new(); self.units() as usize],
            paths: vec![OnceCell::new(); self.units() as usize],
        };
    }

    /// Whether a unit is a test or `#[cfg(test)]`, or inside one: code that only tests
    /// build, with the development dependencies.
    fn test_code(&self, unit: u32) -> bool {
        let (file, mut local) = self.place(unit);
        let m = self.marks(file);
        while local != NONE {
            let u = &m.units[local as usize];
            if u.flags & (marks::TEST | marks::CFG_TEST) != 0 {
                return true;
            }
            local = u.parent;
        }
        false
    }

    /// The package of the procedural macro crate that holds a file, if every crate of the
    /// file is one and there is one.
    fn proc_macro_package(&self, file: u32) -> Option<u32> {
        let layout = self.layout();
        let mut package = None;
        for c in self.crates_of(file) {
            if !is_proc_macro(layout, c) {
                return None;
            }
            package = Some(layout.crates[c as usize].package);
        }
        package
    }

    /// The units that call a macro of a procedural macro package, by name, in crates whose
    /// code can see it: the code that the macros write is theirs.
    fn expansion_sites(&self, package: u32) -> Vec<u32> {
        let layout = self.layout();
        let mut names: Vec<u64> = Vec::new();
        for file in 0..self.world.files().len() as u32 {
            if self.file_macro_package[file as usize] != package {
                continue;
            }
            let m = self.marks(file);
            for u in m.units.iter().filter(|u| u.flags & marks::PROC_MACRO != 0) {
                if u.name != NONE {
                    names.push(self.hash(file, u.name));
                }
                // The names in its attributes: a derive's and its helpers'.
                let attrs = m
                    .toks
                    .iter()
                    .filter(|t| t.class == Class::Loose && u.start <= t.at && t.at < u.name_at);
                names.extend(attrs.map(|t| self.hash(file, t.name)));
            }
        }
        let users = layout.dependents(&[package]);
        let sees_macro = |file: u32| {
            self.crates_of(file).any(|c| {
                let p = layout.crates[c as usize].package;
                p != package && users[p as usize]
            })
        };
        let mut sites = Vec::new();
        for name in names.iter().flat_map(|&n| self.spellings(n)) {
            let from = self.by_name.partition_point(|n| n.0 < name);
            for &(_, file, sym) in self.by_name[from..].iter().take_while(|n| n.0 == name) {
                if !sees_macro(file) {
                    continue;
                }
                let m = self.marks(file);
                let toks = m.toks_named(sym).iter();
                sites.extend(toks.map(|t| self.global(file, m.unit_at(t.at))));
            }
        }
        sites.sort_unstable();
        sites.dedup();
        sites
    }

    /// The module path of a file in each crate that holds it: `(crate, [a, b])`.
    pub fn module_paths(&self, file: u32) -> &[(u32, Vec<String>)] {
        self.memo.modules[file as usize].get_or_init(|| self.find_module_paths(file))
    }

    fn find_module_paths(&self, file: u32) -> ModulePaths {
        let modules = &self.world.laid.modules;
        let from = self.roots.partition_point(|r| r.0 < file);
        let mine = self.roots[from..].iter().take_while(|r| r.0 == file);
        mine.map(|&(_, m)| {
            let mut parts = Vec::new();
            let mut at = &modules[m as usize];
            while at.decl.file != NONE {
                let f = self.world.facts(at.decl.file);
                parts.push(f.name(f.defs[at.decl.def as usize].name).to_string());
                at = &modules[at.parent as usize];
            }
            parts.reverse();
            (modules[m as usize].krate, parts)
        })
        .collect()
    }

    /// The names of the units around a unit and its own: inline modules, the type of an
    /// impl, the unit.
    pub fn chain(&self, unit: u32) -> Vec<String> {
        let (file, mut local) = self.place(unit);
        let m = self.marks(file);
        let mut parts = Vec::new();
        while local != NONE && local != 0 {
            let u = &m.units[local as usize];
            match u.kind {
                UnitKind::Impl => {
                    let at = if u.self_at == NONE {
                        u.trait_at
                    } else {
                        u.self_at
                    };
                    let named = m.toks.iter().find(|t| t.at == at).map(|t| m.name(t.name));
                    parts.push(named.unwrap_or("impl").to_string());
                }
                UnitKind::Doc => parts.push("(doc test)".to_string()),
                _ if u.name != NONE => parts.push(m.name(u.name).to_string()),
                _ => {}
            }
            local = u.parent;
        }
        parts.reverse();
        parts
    }

    /// The names of the inline modules around a unit, outermost first: with the module path
    /// of the file, the path that a test harness gives the tests of the unit's module.
    fn inline_mods(&self, unit: u32) -> Vec<String> {
        let (file, local) = self.place(unit);
        let m = self.marks(file);
        let mut parts = Vec::new();
        let mut at = m.units[local as usize].parent;
        while at != NONE && at != 0 {
            let u = &m.units[at as usize];
            if u.kind == UnitKind::Mod && u.name != NONE {
                parts.push(m.name(u.name).to_string());
            }
            at = u.parent;
        }
        parts.reverse();
        parts
    }

    /// The path that selects the documentation test of a unit: its inline modules, then the
    /// outermost item around the documentation if that item has a name.
    fn doc_scope(&self, doc: u32) -> Vec<String> {
        let (file, local) = self.place(doc);
        let m = self.marks(file);
        let mut parts = self.inline_mods(doc);
        let mut at = m.units[local as usize].parent;
        let mut item = None;
        while at != NONE && at != 0 {
            let u = &m.units[at as usize];
            if u.kind != UnitKind::Mod {
                let named = u.name != NONE && u.kind != UnitKind::MacroCall;
                item = named.then(|| m.name(u.name).to_string());
            }
            at = u.parent;
        }
        parts.extend(item);
        parts
    }

    /// `krate::module::Type::name`, as `callers` shows a definition; a file in no crate by
    /// its path.
    pub fn unit_path(&self, unit: u32) -> &str {
        self.memo.paths[unit as usize].get_or_init(|| self.find_unit_path(unit))
    }

    fn find_unit_path(&self, unit: u32) -> String {
        let (file, _) = self.place(unit);
        let mut parts = match self.module_paths(file).iter().next().cloned() {
            Some((krate, mut parts)) => {
                parts.insert(0, self.layout().crates[krate as usize].name.clone());
                parts
            }
            None => vec![format!("<{}>", self.world.files()[file as usize].path)],
        };
        parts.extend(self.chain(unit));
        let u = self.unit(unit);
        if u.kind == UnitKind::MacroCall {
            let last = parts.last_mut().expect("a name");
            last.push('!');
        }
        parts.join("::")
    }

    pub fn unit_line(&self, unit: u32) -> u32 {
        let (file, local) = self.place(unit);
        let m = self.marks(file);
        m.line(m.units[local as usize].name_at)
    }

    pub fn path_of(&self, unit: u32) -> &str {
        &self.world.files()[self.place(unit).0 as usize].path
    }

    /// The names that `name` is imported as, with itself.
    fn spellings(&self, name: u64) -> Vec<u64> {
        closure(&self.aliased, name)
    }

    /// The names that a spelling may stand for, with itself.
    fn originals(&self, name: u64) -> Vec<u64> {
        closure(&self.aliases, name)
    }

    /// The units that a use of `name` with no exact answer may be a use of.
    fn definers_of(&self, name: u64) -> impl Iterator<Item = u32> + '_ {
        self.originals(name).into_iter().flat_map(move |n| {
            let from = self.definers.partition_point(|d| d.0 < n);
            self.definers[from..]
                .iter()
                .take_while(move |d| d.0 == n)
                .map(|d| d.1)
        })
    }
}

/// For each crate, the bits of the crates whose items its code can name: itself, its
/// dependencies (the build dependencies for a build script, the others for the other
/// targets), and theirs, through any number of steps. With `written`, a procedural macro
/// writes code that names items of the crates that call it, so its row has every bit; a
/// crate with a dependency that was not found or a manifest that was not read may depend
/// on any crate, so its row has every bit too.
fn sees(layout: &Layout, written: bool) -> Vec<u64> {
    let n = layout.crates.len();
    let words = n.div_ceil(64);
    let mut rows = vec![0u64; n * words];
    for (c, k) in layout.crates.iter().enumerate() {
        let proc_macro = is_proc_macro(layout, c as u32);
        let open = k.opaque || (written && proc_macro);
        let row = &mut rows[c * words..][..words];
        if open {
            row.fill(u64::MAX);
            continue;
        }
        let mut todo = vec![c as u32];
        while let Some(d) = todo.pop() {
            let (w, bit) = (d as usize / 64, 1u64 << (d % 64));
            if row[w] & bit != 0 {
                continue;
            }
            row[w] |= bit;
            // The code of a procedural macro runs without its development dependencies.
            let tables = match (d == c as u32, k.kind) {
                (true, TargetKind::Build) => layout::BUILD,
                (true, _) if proc_macro && !written => layout::NORMAL,
                (true, _) => layout::NORMAL | layout::DEV,
                (false, _) => layout::NORMAL,
            };
            let from = layout.deps.partition_point(|x| x.krate < d);
            let own = layout.deps[from..].iter().take_while(|x| x.krate == d);
            for dep in own.filter(|x| x.tables & tables != 0) {
                match dep.target {
                    // A procedural macro crate gives other crates its macros only, which
                    // `Builds` covers: none of its items can be named.
                    DepTarget::Crate(lib) if is_proc_macro(layout, lib) => {}
                    DepTarget::Crate(lib) => todo.push(lib),
                    DepTarget::External => {}
                    DepTarget::Unknown => row.fill(u64::MAX),
                }
            }
        }
    }
    rows
}

fn is_proc_macro(layout: &Layout, krate: u32) -> bool {
    let k = &layout.crates[krate as usize];
    k.lib && layout.packages[k.package as usize].proc_macro
}

/// Whether a token in a macro call can be the name of an item that the call declares.
fn declares(t: &marks::Tok) -> bool {
    matches!(t.class, Class::Loose | Class::Str) && t.flags & marks::LOCAL == 0
}

/// `start`, and every value that the sorted `pairs` lead to from it.
fn closure(pairs: &[(u64, u64)], start: u64) -> Vec<u64> {
    let mut all = vec![start];
    let mut next = 0;
    while next < all.len() {
        let at = all[next];
        let from = pairs.partition_point(|p| p.0 < at);
        for &(_, to) in pairs[from..].iter().take_while(|p| p.0 == at) {
            if !all.contains(&to) {
                all.push(to);
            }
        }
        next += 1;
    }
    all
}

/// The trait methods that operators call: a site of one has no token of its name.
const OPERATORS: [&str; 30] = [
    "neg",
    "not",
    "eq",
    "ne",
    "lt",
    "le",
    "gt",
    "ge",
    "add",
    "sub",
    "mul",
    "div",
    "rem",
    "bitand",
    "bitor",
    "bitxor",
    "shl",
    "shr",
    "add_assign",
    "sub_assign",
    "mul_assign",
    "div_assign",
    "rem_assign",
    "bitand_assign",
    "bitor_assign",
    "bitxor_assign",
    "shl_assign",
    "shr_assign",
    "index",
    "index_mut",
];

/// The walk of one side: the caches that it fills as it goes.
struct Walk<'a> {
    side: &'a Side,
    t: Tables,
    out: Reached,
    /// For each [`Tables::uses`], its uses with no exact answer whose unit this walk had
    /// not reached when it last looked; None before it looks.
    pending: Vec<Option<Pending>>,
}

/// The unit that a walk expands, as [`Walk::step`] needs it.
#[derive(Clone, Copy)]
struct Expanding {
    unit: u32,
    file: u32,
    /// The use has the unit's own name, not one that the unit may declare.
    own: bool,
    /// The level of the unit: a step gives no more.
    at_most: Level,
    /// The unit's file is in a crate.
    in_crate: bool,
}

/// The uses of a name, in the order that the walk takes them: ranges of the arenas of
/// [`Tables`]. A use is named by its index from `occs`.
struct Uses {
    /// The start of the name's uses in [`Tables::occ`].
    occs: u32,
    /// The range of [`Tables::exact`]: the exact uses, by target unit and then index.
    exact: (u32, u32),
    /// The range of [`Tables::wild`]: the uses with no exact answer, in order.
    wild: (u32, u32),
    /// The range of [`Tables::runs`]: the runs of `wild` whose units are in one file, in
    /// order.
    runs: (u32, u32),
    /// `(class of a file, range of [`Tables::seen`])`: the runs whose uses can be uses of a
    /// unit of a file of the class ([`Side::file_class`]), for the classes that walks asked,
    /// sorted.
    seen_by: Vec<(u32, (u32, u32))>,
}

/// What expanding a unit asks of the uses of one spelling of its names.
#[derive(Clone, Copy)]
struct Ask {
    /// The index into [`Tables::uses`].
    uses: u32,
    /// The spelling is of the unit's own name, not one that the unit may declare.
    own: bool,
    /// The range of [`Tables::exact`] whose target is the unit.
    exact: (u32, u32),
    /// The range of [`Tables::seen`] of the runs that can name the unit.
    seen: (u32, u32),
}

/// Uses with no exact answer whose units are in one file.
#[derive(Clone, Copy)]
struct Run {
    file: u32,
    /// The range of [`Uses::wild`], from its start.
    start: u32,
    end: u32,
    /// A unit of the run is an exported macro, which expands in the crates that call it: a
    /// use of the run can be one of a unit of any file.
    anywhere: bool,
}

/// What a walk has left of the uses with no exact answer of a name: those of each run whose
/// unit it had not reached when it last looked are first in the run's range of `wild`.
#[derive(Clone)]
struct Pending {
    /// [`Uses::wild`], reordered within each run.
    wild: Vec<u32>,
    /// For each run, how many of its uses are left.
    left: Vec<u32>,
}

/// The unit of an exact use.
fn target_unit(o: &Occ) -> u32 {
    match o.target {
        Target::Unit(t) => t,
        _ => NONE,
    }
}

impl Tables {
    /// Appends the uses `list` of a name to the arenas.
    fn push_uses(&mut self, side: &Side, list: &[Occ]) -> Uses {
        let base = self.occ.len() as u32;
        self.occ.extend_from_slice(list);
        let (exact, wild, runs) = (self.exact.len(), self.wild.len(), self.runs.len());
        for (i, o) in list.iter().enumerate() {
            if let Target::Unit(_) = o.target {
                self.exact.push(i as u32);
                continue;
            }
            let file = side.place(o.pred).0;
            let anywhere = side.unit(o.pred).flags & marks::EXPORTED_MACRO != 0;
            let at = (self.wild.len() - wild) as u32;
            self.wild.push(i as u32);
            match self.runs[runs..].last_mut() {
                Some(r) if r.file == file => {
                    r.end = at + 1;
                    r.anywhere |= anywhere;
                }
                _ => self.runs.push(Run {
                    file,
                    start: at,
                    end: at + 1,
                    anywhere,
                }),
            }
        }
        self.exact[exact..].sort_unstable_by_key(|&i| (target_unit(&list[i as usize]), i));
        let range = |from: usize, to: usize| (from as u32, to as u32);
        Uses {
            occs: base,
            exact: range(exact, self.exact.len()),
            wild: range(wild, self.wild.len()),
            runs: range(runs, self.runs.len()),
            seen_by: Vec::new(),
        }
    }

    /// The range of `seen` of the runs of the uses `i` that can be uses of a unit of `file`.
    fn seen_by(&mut self, side: &Side, i: usize, file: u32) -> (u32, u32) {
        let class = side.file_class[file as usize];
        let uses = &self.uses[i];
        let j = uses.seen_by.partition_point(|s| s.0 < class);
        if let Some(s) = uses.seen_by.get(j).filter(|s| s.0 == class) {
            return s.1;
        }
        let from = self.seen.len();
        let runs = self.runs[uses.runs.0 as usize..uses.runs.1 as usize].iter();
        let runs = runs.enumerate();
        let runs = runs.filter(|(_, r)| r.anywhere || side.can_name(r.file, file));
        self.seen.extend(runs.map(|(i, _)| i as u32));
        let range = (from as u32, self.seen.len() as u32);
        self.uses[i].seen_by.insert(j, (class, range));
        range
    }
}

/// What a walk asks of a side, built on first use. It depends on the side alone, so the walks
/// of one side share it: a session that walks a revision again builds none of it again.
#[derive(Default)]
struct Tables {
    /// For each file that was asked, `(offset, site, segment)` of each site segment, sorted.
    site_at: Vec<Option<Vec<(u32, u32, u32)>>>,
    /// For each file that was asked, the indices of its tokens by offset.
    by_at: Vec<Option<Vec<u32>>>,
    /// `(hash of a name, index into uses)` of each name that was asked, sorted.
    occs: Vec<(u64, u32)>,
    uses: Vec<Uses>,
    /// The arenas of [`Uses`]: the uses of each name, then of each name the indices of its
    /// exact uses, of its other uses, and its runs of those.
    occ: Vec<Occ>,
    exact: Vec<u32>,
    wild: Vec<u32>,
    runs: Vec<Run>,
    /// Lists of runs of [`Uses::runs`], from its start: those that can name a class of files.
    seen: Vec<u32>,
    /// For each unit, the range of `asks` that expanding it asks; `(NONE, 0)` until asked.
    plans: Vec<(u32, u32)>,
    asks: Vec<Ask>,
    /// The foreign items, once asked.
    foreign: Option<Vec<u32>>,
    /// `(package, units)`: the expansion sites of each procedural macro package that was
    /// asked.
    expansions: Vec<(u32, Vec<u32>)>,
    /// `(unit, units)`: what the header of each impl, or the tokens of each macro call, that
    /// was asked name ([`Walk::named_in`]), sorted.
    named: Vec<(u32, Vec<u32>)>,
    /// `(impl, type)`: [`Walk::impl_type`] of each impl that was asked, sorted.
    impl_types: Vec<(u32, Option<u32>)>,
}

impl<'a> Walk<'a> {
    fn new(side: &'a Side, mut t: Tables) -> Walk<'a> {
        let files = side.world.files().len();
        let units = side.units() as usize;
        if t.site_at.len() != files {
            t = Tables {
                site_at: vec![None; files],
                by_at: vec![None; files],
                plans: vec![(NONE, 0); units],
                ..Tables::default()
            };
        }
        Walk {
            side,
            t,
            out: Reached {
                level: vec![Level::No; units],
                next: vec![NONE; units],
                step: vec![Step::Seed; units],
                counters: Counters::default(),
            },
            pending: Vec::new(),
        }
    }

    /// The site segment at an offset of a file, if there is one.
    fn site(&mut self, file: u32, at: u32) -> Option<(u32, u32)> {
        let side = self.side;
        let table = self.t.site_at[file as usize].get_or_insert_with(|| {
            let (facts, m) = (side.world.facts(file), side.marks(file));
            let mut table = Vec::new();
            for (i, site) in facts.sites.iter().enumerate() {
                for (k, seg) in facts.segs(site.path).iter().enumerate() {
                    table.push((m.offset(seg.line, seg.col), i as u32, k as u32));
                }
            }
            table.sort_unstable();
            table
        });
        let i = table.partition_point(|s| s.0 < at);
        table.get(i).filter(|s| s.0 == at).map(|s| (s.1, s.2))
    }

    /// What a token of a file can be a use of. Several for a call that a trait dispatches.
    fn targets(&mut self, file: u32, tok: &marks::Tok, out: &mut Vec<Target>) {
        out.clear();
        let side = self.side;
        let Some((site, seg)) = self.site(file, tok.at) else {
            return out.push(match tok.class {
                Class::Pat => Target::WildPat,
                _ => Target::Wild(Reason::MacroArgs),
            });
        };
        let mut outs = Vec::new();
        side.world.site(file, site, &mut outs);
        self.out.counters.sites += 1;
        match outs.get(seg as usize).copied() {
            Some(Outcome::Resolved(id)) => {
                out.push(Target::Unit(side.unit_of(id)));
                if side.world.is_trait_fn(id) {
                    let impls = side.world.dispatch(id);
                    out.extend(impls.into_iter().map(|i| Target::Unit(side.unit_of(i))));
                }
            }
            Some(Outcome::Dispatch(id)) => {
                out.push(Target::Unit(side.unit_of(id)));
                let impls = side.world.dispatch(id);
                out.extend(impls.into_iter().map(|i| Target::Unit(side.unit_of(i))));
            }
            Some(Outcome::Root(_) | Outcome::External) => {}
            // The head of a path that is a local or a generic parameter names no item.
            Some(Outcome::Unknown(Reason::Bound)) if seg == 0 => {}
            Some(Outcome::Unknown(reason)) => {
                // `Type::name` with a type of the repository: an item of that type.
                let owner = match seg.checked_sub(1).map(|k| outs[k as usize]) {
                    Some(Outcome::Resolved(id)) => {
                        let unit = side.unit_of(id);
                        let kind = side.unit(unit).kind;
                        matches!(kind, UnitKind::Struct | UnitKind::Enum | UnitKind::Union)
                            .then_some(unit)
                    }
                    _ => None,
                };
                out.push(match owner {
                    Some(unit) => Target::WildIn(unit),
                    None => Target::Wild(reason),
                });
            }
            None => out.push(Target::Wild(Reason::MacroArgs)),
        }
    }

    /// The uses of a name in every file: the index of its entry in `occs`.
    fn occs(&mut self, name: u64) -> usize {
        let i = self.t.occs.partition_point(|o| o.0 < name);
        if let Some(o) = self.t.occs.get(i).filter(|o| o.0 == name) {
            return o.1 as usize;
        }
        self.out.counters.names += 1;
        let side = self.side;
        let mut list = Vec::new();
        let mut targets = Vec::new();
        let from = side.by_name.partition_point(|n| n.0 < name);
        let files: Vec<(u32, u32)> = side.by_name[from..]
            .iter()
            .take_while(|n| n.0 == name)
            .map(|n| (n.1, n.2))
            .collect();
        for (file, sym) in files {
            let m = side.marks(file);
            for tok in m.toks_named(sym) {
                self.out.counters.tokens += 1;
                let pred = side.global(file, m.unit_at(tok.at));
                self.targets(file, tok, &mut targets);
                list.extend(targets.iter().map(|&target| Occ {
                    pred,
                    at: tok.at,
                    target,
                    local: tok.flags & marks::LOCAL != 0,
                }));
            }
            let from = m.doc_toks.partition_point(|d| d.0 < sym);
            for &(_, unit) in m.doc_toks[from..].iter().take_while(|d| d.0 == sym) {
                list.push(Occ {
                    pred: side.global(file, unit),
                    at: m.units[unit as usize].start,
                    target: Target::Wild(Reason::MacroArgs),
                    local: false,
                });
            }
        }
        let from = side.doc_names.partition_point(|d| d.0 < name);
        for &(_, unit) in side.doc_names[from..].iter().take_while(|d| d.0 == name) {
            list.push(Occ {
                pred: unit,
                at: side.unit(unit).start,
                target: Target::Wild(Reason::MacroArgs),
                local: false,
            });
        }
        // An operator is a site with no token: `a == b` for `eq`.
        if let Some(op) = OPERATORS.iter().find(|op| id_hash(op) == name) {
            for file in 0..side.world.files().len() as u32 {
                let (facts, m) = (side.world.facts(file), side.marks(file));
                let Some(sym) = facts.sym(op) else { continue };
                for site in facts.sites.iter().filter(|s| s.recv == Recv::Operator) {
                    let seg = facts.segs(site.path)[0];
                    if seg.name == sym {
                        let at = m.offset(seg.line, seg.col);
                        list.push(Occ {
                            pred: side.global(file, m.unit_at(at)),
                            at,
                            target: Target::Wild(Reason::Operator),
                            local: false,
                        });
                    }
                }
            }
        }
        let id = self.t.uses.len();
        let uses = self.t.push_uses(side, &list);
        self.t.uses.push(uses);
        self.t.occs.insert(i, (name, id as u32));
        id
    }

    /// The tokens of a file from `from` to `to`, by offset.
    fn toks_in(&mut self, file: u32, from: u32, to: u32) -> Vec<marks::Tok> {
        let side = self.side;
        let toks = &side.marks(file).toks;
        let by_at = self.t.by_at[file as usize].get_or_insert_with(|| {
            let mut by_at: Vec<u32> = (0..toks.len() as u32).collect();
            by_at.sort_unstable_by_key(|&i| (toks[i as usize].at, i));
            by_at
        });
        let a = by_at.partition_point(|&i| toks[i as usize].at < from);
        let b = by_at.partition_point(|&i| toks[i as usize].at < to);
        by_at[a..b].iter().map(|&i| toks[i as usize]).collect()
    }

    /// The units that the tokens of a unit from `from` to `to` name: exact ones, and for a
    /// token with no exact answer, everything of the name. A unit is always asked with the
    /// same span: an impl's header, a macro call's tokens.
    fn named_in(&mut self, unit: u32, from: u32, to: u32) -> Vec<u32> {
        let k = self.t.named.partition_point(|n| n.0 < unit);
        if let Some(n) = self.t.named.get(k).filter(|n| n.0 == unit) {
            return n.1.clone();
        }
        let found = self.find_named_in(unit, from, to);
        self.t.named.insert(k, (unit, found.clone()));
        found
    }

    fn find_named_in(&mut self, unit: u32, from: u32, to: u32) -> Vec<u32> {
        let side = self.side;
        let (file, local) = side.place(unit);
        let m = side.marks(file);
        let mut found = Vec::new();
        let mut targets = Vec::new();
        for tok in self.toks_in(file, from, to) {
            if m.unit_at(tok.at) != local || tok.flags & marks::LOCAL != 0 {
                continue;
            }
            self.out.counters.tokens += 1;
            self.targets(file, &tok, &mut targets);
            for t in &targets {
                match *t {
                    Target::Unit(u) => found.push(u),
                    Target::Wild(_) | Target::WildIn(_) | Target::WildPat => {
                        // The unit's crate names only what it can see.
                        let name = side.hash(file, tok.name);
                        let seen = side.definers_of(name).filter(|&d| {
                            side.can_name(file, side.place(d).0) && self.admits(*t, d, true)
                        });
                        found.extend(seen.collect::<Vec<u32>>());
                    }
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        found.retain(|&u| u != unit);
        found
    }

    /// The type that an impl is for, if its self type resolves to a struct, enum or union.
    fn impl_type(&mut self, unit: u32) -> Option<u32> {
        let k = self.t.impl_types.partition_point(|t| t.0 < unit);
        if let Some(t) = self.t.impl_types.get(k).filter(|t| t.0 == unit) {
            return t.1;
        }
        let ty = self.find_impl_type(unit);
        self.t.impl_types.insert(k, (unit, ty));
        ty
    }

    fn find_impl_type(&mut self, unit: u32) -> Option<u32> {
        let side = self.side;
        let (file, _) = side.place(unit);
        let at = side.unit(unit).self_at;
        let (site, seg) = self.site(file, at)?;
        let mut outs = Vec::new();
        side.world.site(file, site, &mut outs);
        match outs.get(seg as usize) {
            Some(&Outcome::Resolved(id)) => {
                let ty = side.unit_of(id);
                let kind = side.unit(ty).kind;
                matches!(kind, UnitKind::Struct | UnitKind::Enum | UnitKind::Union).then_some(ty)
            }
            _ => None,
        }
    }

    /// Whether a use with no exact answer can be a use of `unit`. `own` says that the use
    /// has the unit's own name, not one that the unit may declare.
    fn admits(&mut self, target: Target, unit: u32, own: bool) -> bool {
        let side = self.side;
        let u = *side.unit(unit);
        match target {
            Target::Unit(t) => t == unit,
            Target::Wild(_) => true,
            Target::WildPat => {
                let value = matches!(
                    u.kind,
                    UnitKind::Const | UnitKind::Static | UnitKind::Struct | UnitKind::Enum
                );
                value || !own
            }
            Target::WildIn(ty) => {
                if unit == ty || !own {
                    return true;
                }
                let (file, _) = side.place(unit);
                let parent = match u.parent {
                    NONE => return false,
                    p => side.global(file, p),
                };
                match side.unit(parent).kind {
                    UnitKind::Trait => true,
                    UnitKind::Impl => self.impl_type(parent).is_none_or(|t| t == ty),
                    // A macro call may declare an item of any type.
                    UnitKind::MacroCall | UnitKind::MacroDef => true,
                    _ => false,
                }
            }
        }
    }

    /// The step from use `k` of [`Tables::uses`] `i` to the unit that a walk expands, if
    /// there is one.
    fn step(&mut self, i: usize, k: u32, x: &Expanding, out: &mut Vec<(u32, Step, bool)>) {
        let side = self.side;
        let Expanding {
            unit,
            file,
            own,
            at_most,
            in_crate,
        } = *x;
        let occ = self.t.occ[(self.t.uses[i].occs + k) as usize];
        if occ.pred == unit || (!own && occ.local) {
            return;
        }
        let step = match occ.target {
            Target::Unit(t) if t == unit => Step::Exact(occ.at),
            Target::Unit(_) => return,
            Target::Wild(reason) => Step::Name(occ.at, reason),
            Target::WildIn(_) => Step::Name(occ.at, Reason::TraitItem),
            Target::WildPat => Step::Name(occ.at, Reason::Bound),
        };
        // A step with no exact answer only makes its unit possible: a unit
        // already reached gains nothing from it, and one as high as this unit
        // gains nothing from an exact step.
        let exact = matches!(step, Step::Exact(_));
        let has = self.out.level[occ.pred as usize];
        if (!exact && has != Level::No) || has >= at_most {
            return;
        }
        // A name with no exact answer can be the unit's only where the
        // unit's crate is visible, unless an exported macro names it, which
        // expands in the crates that call it.
        let pred_file = side.place(occ.pred).0;
        let visible = exact
            || side.unit(occ.pred).flags & marks::EXPORTED_MACRO != 0
            || side.can_name(pred_file, file);
        if !visible || !self.admits(occ.target, unit, own) {
            return;
        }
        // A procedural macro names what it cannot call only in the code that it
        // writes, which runs where its macros are called.
        let callable = in_crate && side.can_call(pred_file, file);
        let written = (!exact && !callable && !side.test_code(occ.pred))
            .then(|| side.file_macro_package[pred_file as usize])
            .filter(|&p| p != NONE);
        // Its own code outside macro calls runs in the compiler, where only
        // its dependencies are.
        let in_tokens = matches!(step, Step::Name(_, Reason::MacroArgs))
            || side.unit(occ.pred).kind == UnitKind::MacroDef;
        match written {
            Some(_) if !in_tokens => {}
            Some(package) => {
                let i = match self.t.expansions.iter().position(|e| e.0 == package) {
                    Some(i) => i,
                    None => {
                        let sites = side.expansion_sites(package);
                        self.t.expansions.push((package, sites));
                        self.t.expansions.len() - 1
                    }
                };
                // The code it writes names what the caller's crate sees.
                let sites = self.t.expansions[i].1.iter();
                // A unit already reached gains nothing from a possible step.
                let level = &self.out.level;
                let seen = sites.filter(|&&s| {
                    level[s as usize] == Level::No && side.can_name(side.place(s).0, file)
                });
                out.extend(seen.map(|&s| (s, Step::Expands, false)));
            }
            None => out.push((occ.pred, step, exact)),
        }
    }

    /// The range of [`Tables::asks`] that expanding `unit` asks.
    fn plan(&mut self, unit: u32) -> (usize, usize) {
        let (start, len) = self.t.plans[unit as usize];
        if start != NONE {
            return (start as usize, (start + len) as usize);
        }
        let side = self.side;
        let (file, local) = side.place(unit);
        let m = side.marks(file);
        let u = m.units[local as usize];
        // The names that a use of this unit can have: its own, and what it may declare.
        let mut names: Vec<(u64, bool)> = Vec::new();
        let named = !matches!(
            u.kind,
            UnitKind::File | UnitKind::Mod | UnitKind::Impl | UnitKind::Doc | UnitKind::MacroCall
        );
        if named && u.name != NONE {
            names.push((side.hash(file, u.name), true));
        }
        match u.kind {
            UnitKind::Enum => {
                let mine = m.variants.iter().filter(|v| v.1 == local);
                names.extend(mine.map(|v| (side.hash(file, v.0), false)));
            }
            UnitKind::MacroCall | UnitKind::MacroDef => {
                for t in self.toks_in(file, u.start, u.end) {
                    let declares = declares(&t)
                        && (u.kind == UnitKind::MacroCall || t.flags & marks::DEFINES != 0);
                    if declares && m.unit_at(t.at) == local {
                        names.push((side.hash(file, t.name), false));
                    }
                }
            }
            _ => {}
        }
        names.sort_unstable();
        names.dedup_by(|b, a| {
            a.1 |= b.1;
            a.0 == b.0
        });
        let start = self.t.asks.len();
        for (name, own) in names {
            for spelling in side.spellings(name) {
                let i = self.occs(spelling);
                let t = &mut self.t;
                let seen = t.seen_by(side, i, file);
                let uses = &t.uses[i];
                let (base, (a, b)) = (uses.occs as usize, uses.exact);
                let exact = &t.exact[a as usize..b as usize];
                let target = |e: &u32| target_unit(&t.occ[base + *e as usize]);
                let from = exact.partition_point(|e| target(e) < unit);
                let to = from
                    + exact[from..]
                        .iter()
                        .take_while(|e| target(e) == unit)
                        .count();
                t.asks.push(Ask {
                    uses: i as u32,
                    own,
                    exact: (a + from as u32, a + to as u32),
                    seen,
                });
            }
        }
        let end = self.t.asks.len();
        self.t.plans[unit as usize] = (start as u32, (end - start) as u32);
        (start, end)
    }

    /// Every unit that reaches `unit` in one step, each with the step.
    fn preds(&mut self, unit: u32, out: &mut Vec<(u32, Step, bool)>) {
        out.clear();
        let side = self.side;
        let (file, local) = side.place(unit);
        let m = side.marks(file);
        let u = m.units[local as usize];
        let (from, to) = self.plan(unit);
        // What a step from this unit can give its unit: [`Walk::run`] takes it only if it
        // is more than that unit has.
        let at_most = self.out.level[unit as usize];
        let in_crate = side.crates_of(file).next().is_some();
        for a in from..to {
            let ask = self.t.asks[a];
            let i = ask.uses as usize;
            let x = Expanding {
                unit,
                file,
                own: ask.own,
                at_most,
                in_crate,
            };
            if self.pending.len() <= i {
                self.pending.resize(i + 1, None);
            }
            let uses = &self.t.uses[i];
            let (base, runs) = (uses.occs as usize, uses.runs.0 as usize);
            let mut pending = self.pending[i].take().unwrap_or_else(|| {
                let t = &self.t;
                Pending {
                    wild: t.wild[uses.wild.0 as usize..uses.wild.1 as usize].to_vec(),
                    left: t.runs[runs..uses.runs.1 as usize]
                        .iter()
                        .map(|r| r.end - r.start)
                        .collect(),
                }
            });
            // The exact uses of this unit and the pending uses of the runs that can name it,
            // in the order of the uses, dropping those whose unit is reached: the others
            // cannot step to it.
            let (mut next, end) = (ask.exact.0 as usize, ask.exact.1 as usize);
            self.out.counters.uses += (end - next) as u64;
            for n in ask.seen.0 as usize..ask.seen.1 as usize {
                let r = self.t.seen[n] as usize;
                let start = self.t.runs[runs + r].start as usize;
                let left = pending.left[r] as usize;
                self.out.counters.uses += left as u64;
                let mut keep = start;
                for p in start..start + left {
                    let k = pending.wild[p];
                    while next < end && self.t.exact[next] < k {
                        self.step(i, self.t.exact[next], &x, out);
                        next += 1;
                    }
                    let pred = self.t.occ[base + k as usize].pred;
                    if self.out.level[pred as usize] != Level::No {
                        continue;
                    }
                    pending.wild[keep] = k;
                    keep += 1;
                    self.step(i, k, &x, out);
                }
                pending.left[r] = (keep - start) as u32;
            }
            while next < end {
                self.step(i, self.t.exact[next], &x, out);
                next += 1;
            }
            self.pending[i] = Some(pending);
        }
        // A file in no crate is compiled or read by the units that name it.
        if side.crates_of(file).next().is_none() {
            out.extend(side.readers(file).iter().map(|&r| (r, Step::Reads, false)));
        }
        // Documentation from a file that was not found may name anything.
        for &doc in &side.open_docs {
            if self.out.level[doc as usize] == Level::No && side.can_name(side.place(doc).0, file) {
                let at = side.unit(doc).start;
                out.push((doc, Step::Name(at, Reason::MacroArgs), false));
            }
        }
        let parent = (u.parent != NONE).then(|| side.global(file, u.parent));
        // An item of a trait impl runs for whoever has the type or the trait.
        if let Some(p) = parent {
            let pu = *side.unit(p);
            if pu.kind == UnitKind::Impl && pu.flags & marks::TRAIT_IMPL != 0 {
                let named = self.named_in(p, pu.start, pu.body);
                out.extend(named.into_iter().map(|n| (n, Step::Implicit, false)));
            }
        }
        match u.kind {
            // The items of an impl or a trait use its header: the type, the bounds.
            UnitKind::Impl | UnitKind::Trait => {
                let kids = m
                    .units
                    .iter()
                    .enumerate()
                    .filter(|(_, k)| k.parent == local);
                out.extend(kids.map(|(i, _)| (side.global(file, i as u32), Step::Inside, true)));
            }
            // A macro call may implement a trait for what its tokens name, or register it.
            UnitKind::MacroCall if side.macro_call(unit).impls => {
                let named = self.named_in(unit, u.start, u.end);
                out.extend(named.into_iter().map(|n| (n, Step::Generated, false)));
            }
            // In an impl, it may declare items under names that are not written: whoever
            // names the impl's type or trait may use them.
            UnitKind::MacroCall if side.associated(unit) && side.macro_call(unit).names => {
                let p = side.global(file, u.parent);
                let pu = *side.unit(p);
                let named = self.named_in(p, pu.start, pu.body);
                out.extend(named.into_iter().map(|n| (n, Step::Implicit, false)));
            }
            _ => {}
        }
        if u.flags & marks::NO_MANGLE != 0 {
            let foreign = self.t.foreign.get_or_insert_with(|| {
                (0..side.units())
                    .filter(|&g| side.unit(g).flags & marks::FOREIGN != 0)
                    .collect()
            });
            out.extend(foreign.iter().map(|&f| (f, Step::Exported, false)));
        }
    }

    /// Walks backward from the seeds. A unit is expanded at most twice: when it is first
    /// reached, and when a certain chain reaches a unit that was possible.
    /// What the seeds reach, and the tables for the next walk of the side.
    fn run(mut self, seeds: &[Seed]) -> (Reached, Tables) {
        let mut queue: Vec<u32> = Vec::new();
        for s in seeds {
            let level = match s.why {
                SeedWhy::Import | SeedWhy::Reads => Level::Possible,
                _ => Level::Certain,
            };
            self.out.level[s.unit as usize] = level;
            queue.push(s.unit);
        }
        let mut preds = Vec::new();
        let mut head = 0;
        while head < queue.len() {
            let unit = queue[head];
            head += 1;
            self.out.counters.units += 1;
            let level = self.out.level[unit as usize];
            self.preds(unit, &mut preds);
            for &(pred, step, exact) in &preds {
                self.out.counters.edges += 1;
                let reached = match (level, exact) {
                    (Level::Certain, true) => Level::Certain,
                    _ => Level::Possible,
                };
                if reached > self.out.level[pred as usize] {
                    self.out.level[pred as usize] = reached;
                    self.out.next[pred as usize] = unit;
                    self.out.step[pred as usize] = step;
                    queue.push(pred);
                }
            }
        }
        (self.out, self.t)
    }
}

impl Sides {
    /// Turns the item-diff into the changed units of each side, and the changed paths that
    /// no unit holds into widenings.
    pub fn scope(self) -> Scoped {
        let mut s = Scoped {
            old_seeds: Vec::new(),
            new_seeds: Vec::new(),
            widened: Vec::new(),
            softs: Vec::new(),
            old_soft: Vec::new(),
            new_soft: Vec::new(),
            sides: self,
        };
        let sides = &s.sides;
        let (mut old_seeds, mut new_seeds, mut widened) = (Vec::new(), Vec::new(), Vec::new());
        let (mut softs, mut old_soft, mut new_soft) = (Vec::new(), Vec::new(), Vec::new());
        for f in &sides.diff.files {
            let old_path = match &f.status {
                FileStatus::Renamed { from, .. } => from.as_str(),
                _ => f.path.as_str(),
            };
            let whole = !matches!(f.status, FileStatus::Modified);
            let old = (&sides.old, old_path, &mut old_seeds);
            let new = (&sides.new, f.path.as_str(), &mut new_seeds);
            for (side, path, seeds) in [old, new] {
                let Some(file) = side.file(path) else {
                    continue;
                };
                if whole {
                    let all = 0..side.marks(file).units.len() as u32;
                    seeds.extend(all.map(|u| Seed {
                        unit: side.global(file, u),
                        why: SeedWhy::File,
                    }));
                }
            }
            for c in &f.changes {
                let mut item = |new_side: bool, path: &str, it: &Item, why, deep| {
                    let (side, seeds) = match new_side {
                        true => (&sides.new, &mut new_seeds),
                        false => (&sides.old, &mut old_seeds),
                    };
                    side.seed_item(path, it, why, deep, seeds);
                };
                match c {
                    Change::Added(it) => item(true, &f.path, it, SeedWhy::Added, true),
                    Change::Removed(it) => item(false, old_path, it, SeedWhy::Removed, true),
                    Change::Changed {
                        old,
                        new,
                        signature,
                        attrs,
                        ..
                    } => {
                        let deep = *signature || *attrs;
                        let (mut o, mut n) = (Vec::new(), Vec::new());
                        sides
                            .old
                            .seed_item(old_path, old, SeedWhy::Changed, deep, &mut o);
                        sides
                            .new
                            .seed_item(&f.path, new, SeedWhy::Changed, deep, &mut n);
                        let soft = !deep
                            && sides.old.soft(old_path, old, &o)
                            && sides.new.soft(&f.path, new, &n);
                        match soft {
                            true => {
                                let k = softs.len() as u32;
                                old_soft.extend(o.iter().map(|x| (x.unit, k)));
                                new_soft.extend(n.iter().map(|x| (x.unit, k)));
                                softs.push(Soft {
                                    old_path: old_path.to_string(),
                                    old: old.clone(),
                                    path: f.path.clone(),
                                    new: new.clone(),
                                });
                            }
                            false => {
                                old_seeds.extend(o);
                                new_seeds.extend(n);
                            }
                        }
                        if *attrs {
                            let sides = [(&sides.old, old_path, old), (&sides.new, &f.path, new)];
                            for (i, (side, path, it)) in sides.into_iter().enumerate() {
                                if let Some(reach) = side.cfg_item(path, it) {
                                    let name = format!("{path}: {}", it.qualified_name());
                                    widened.push((Widen::Cfg(name), reach, i == 1));
                                }
                            }
                        }
                    }
                    Change::Moved { from, old, new, .. } => {
                        item(false, from, old, SeedWhy::Moved, true);
                        item(true, &f.path, new, SeedWhy::Moved, true);
                    }
                    Change::UseAdded(u) => sides.new.seed_use(&f.path, u, &mut new_seeds),
                    Change::UseRemoved(u) => sides.old.seed_use(old_path, u, &mut old_seeds),
                    Change::UseChanged { old, new, .. } => {
                        sides.old.seed_use(old_path, old, &mut old_seeds);
                        sides.new.seed_use(&f.path, new, &mut new_seeds);
                    }
                    Change::TopLevelAdded(t)
                    | Change::TopLevelRemoved(t)
                    | Change::TopLevelChanged { new: t, .. } => {
                        let mut top = |new_side: bool, path: &str, line: u32, label: &str| {
                            let (side, seeds) = match new_side {
                                true => (&sides.new, &mut new_seeds),
                                false => (&sides.old, &mut old_seeds),
                            };
                            // The documentation of the module runs as its doc tests only;
                            // `#![doc(..)]` may change how every doc test runs.
                            let doc_value = label
                                .strip_prefix("#![doc")
                                .is_some_and(|rest| rest.trim_start().starts_with('='));
                            let doc = label == "inner doc comments" || doc_value;
                            if doc {
                                side.seed_inner_docs(path, seeds);
                            } else if !side.seed_line(path, line, seeds) {
                                let w = Widen::TopLevel(path.to_string(), label.to_string());
                                widened.push((w, side.reach_of(path), new_side));
                            }
                        };
                        match c {
                            Change::TopLevelAdded(_) => top(true, &f.path, t.line, &t.label),
                            Change::TopLevelRemoved(_) => top(false, old_path, t.line, &t.label),
                            Change::TopLevelChanged { old, new } => {
                                top(false, old_path, old.line, &old.label);
                                top(true, &f.path, new.line, &new.label);
                            }
                            _ => unreachable!("matched above"),
                        }
                    }
                }
            }
        }
        for p in &sides.paths {
            let sides_of = [(&sides.old, p.old, false), (&sides.new, p.new, true)];
            let there = sides_of.iter().filter(|s| s.1);
            let name = p.path.rsplit('/').next().unwrap_or(&p.path);
            let build = sides.builds.iter().find(|b| b.0 == p.path).map(|b| &b.1);
            if let Some(hit) = build.and_then(|b| sides.new.build_reach(&p.path, b)) {
                for package in hit {
                    let reach = Reach::Dependents(package);
                    widened.push((Widen::Manifest(p.path.clone()), reach, true));
                }
                continue;
            }
            if name == "Cargo.toml" || build_input(&p.path) {
                for &(side, _, new_side) in there {
                    let reach = match name {
                        "Cargo.toml" => side.manifest_reach(&p.path),
                        _ => Reach::All,
                    };
                    widened.push((Widen::Manifest(p.path.clone()), reach, new_side));
                }
                continue;
            }
            let rs = p.path.ends_with(".rs");
            let in_crate = |side: &Side| {
                side.file(&p.path)
                    .is_some_and(|f| side.crates_of(f).next().is_some())
            };
            if rs && there.clone().all(|&(side, _, _)| in_crate(side)) {
                continue;
            }
            let widen = || match rs {
                true => Widen::NoCrate(p.path.clone()),
                false => Widen::Other(p.path.clone()),
            };
            // Code reads a file by a name: the units whose strings name it read it. A hidden
            // file may be read without one, and a `.rs` file that no string names may be
            // compiled in.
            let namers = match hidden(&p.path) {
                true => Vec::new(),
                false => sides.new.namers(&p.path, true),
            };
            if namers.is_empty() && (rs || hidden(&p.path)) {
                for &(side, _, new_side) in there {
                    widened.push((widen(), side.reach_of(&p.path), new_side));
                }
            }
            let new = &sides.new;
            for (file, local) in namers {
                match new.crates_of(file).next() {
                    Some(_) => new_seeds.push(Seed {
                        unit: new.global(file, local),
                        why: SeedWhy::Reads,
                    }),
                    None => {
                        let reach = new.reach_of(&new.world.files()[file as usize].path);
                        widened.push((widen(), reach, true));
                    }
                }
            }
        }
        for (seeds, soft) in [
            (&mut old_seeds, &mut old_soft),
            (&mut new_seeds, &mut new_soft),
        ] {
            // Every soft seed is a seed. A unit that another change seeds too is not soft.
            soft.sort_unstable();
            soft.dedup();
            let changed = soft.iter().map(|&(unit, _)| Seed {
                unit,
                why: SeedWhy::Changed,
            });
            let changed: Vec<Seed> = changed.collect();
            seeds.sort_unstable_by_key(|s| s.unit);
            soft.retain(|x| seeds.binary_search_by_key(&x.0, |s| s.unit).is_err());
            seeds.extend(changed);
            // One seed per unit: the first reason in the order of `SeedWhy`.
            seeds.sort_unstable();
            seeds.dedup_by_key(|s| s.unit);
        }
        widened.sort();
        widened.dedup();
        (s.old_seeds, s.new_seeds, s.widened) = (old_seeds, new_seeds, widened);
        (s.softs, s.old_soft, s.new_soft) = (softs, old_soft, new_soft);
        s
    }
}

impl Side {
    pub fn file(&self, path: &str) -> Option<u32> {
        let files = self.world.files();
        files
            .binary_search_by(|f| f.path.as_str().cmp(path))
            .ok()
            .map(|i| i as u32)
    }

    /// The package of a path with its dependents, or every package for a path in none.
    fn reach_of(&self, path: &str) -> Reach {
        self.layout()
            .package_of(path)
            .map_or(Reach::All, Reach::Dependents)
    }

    /// The packages that a changed lockfile or manifest reaches by what changed in it, or
    /// `None` if any build may change. A lockfile reaches the packages of its directory whose
    /// locked dependencies changed; a manifest, those that use a changed workspace
    /// dependency.
    fn build_reach(&self, path: &str, change: &BuildChange) -> Option<Vec<u32>> {
        let layout = self.layout();
        let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
        let under = |k: &layout::Package| {
            dir.is_empty() || k.dir == dir || k.dir.starts_with(&format!("{dir}/"))
        };
        let packages = layout.packages.iter().enumerate().filter(|(_, k)| under(k));
        let hit: Vec<u32> = match change {
            BuildChange::Any => return None,
            BuildChange::Locked(names) => packages
                .filter(|(_, k)| names.binary_search(&k.name).is_ok())
                .map(|(i, _)| i as u32)
                .collect(),
            BuildChange::Deps(keys) => {
                let names: Vec<String> = keys.iter().map(|k| k.replace('-', "_")).collect();
                let uses = |p: u32| {
                    layout.deps.iter().any(|d| {
                        layout.crates[d.krate as usize].package == p && names.contains(&d.name)
                    })
                };
                packages
                    .map(|(i, _)| i as u32)
                    .filter(|&p| uses(p))
                    .collect()
            }
        };
        Some(hit)
    }

    /// A manifest of a package that is not the root of the tree reaches the package; any
    /// other manifest, a workspace's, reaches everything.
    fn manifest_reach(&self, path: &str) -> Reach {
        let dir = path.strip_suffix("/Cargo.toml").unwrap_or("");
        let packages = self.layout().packages.iter();
        match packages.enumerate().find(|(_, p)| p.dir == dir) {
            Some((i, p)) if !p.dir.is_empty() => Reach::Dependents(i as u32),
            _ => Reach::All,
        }
    }

    /// Seeds the units of an item of the diff: the unit with its span, and with `deep` the
    /// units inside it. A container whose own code changed seeds its macro calls, or if it
    /// has none, everything inside.
    fn seed_item(&self, path: &str, it: &Item, why: SeedWhy, deep: bool, seeds: &mut Vec<Seed>) {
        let Some(file) = self.file(path) else { return };
        let m = self.marks(file);
        let exact = m
            .units
            .iter()
            .position(|u| u.start == it.start && u.end == it.end && u.kind != UnitKind::Doc);
        let top = exact.map_or_else(|| m.unit_at(it.start), |u| u as u32);
        let inside = |u: &Unit| u.start >= it.start && u.start < it.end;
        let container = matches!(it.kind, Kind::Mod | Kind::Impl | Kind::Trait);
        let calls = |u: &Unit| u.kind == UnitKind::MacroCall && u.parent == top;
        let deep = deep || !container || !m.units.iter().any(|u| inside(u) && calls(u));
        let mut push = |u: u32| {
            seeds.push(Seed {
                unit: self.global(file, u),
                why,
            })
        };
        push(top);
        for (i, u) in m.units.iter().enumerate() {
            if i as u32 != top && inside(u) && (deep || calls(u) || u.kind == UnitKind::Doc) {
                push(i as u32);
            }
        }
    }

    /// The walk of `tests` from items of this side, as if their bodies changed: what reaches
    /// them, and the tests that do. `empty` is the side of an empty tree.
    pub fn reach_items(self, empty: Side, items: &[(String, Item)]) -> Selection {
        let mut seeds = Vec::new();
        for (path, it) in items {
            self.seed_item(path, it, SeedWhy::Changed, false, &mut seeds);
        }
        seeds.sort_unstable();
        seeds.dedup_by_key(|s| s.unit);
        let sides = Sides {
            diff: ItemDiff::default(),
            paths: Vec::new(),
            builds: Vec::new(),
            old: empty,
            new: self,
        };
        Scoped {
            sides,
            old_seeds: Vec::new(),
            new_seeds: seeds,
            widened: Vec::new(),
            softs: Vec::new(),
            old_soft: Vec::new(),
            new_soft: Vec::new(),
        }
        .walk()
        .select()
    }

    /// Whether a change of the body of `it`, which seeds `seeds`, is soft: a function in a
    /// crate's code that is neither a `const fn` nor generated, whose units and the units
    /// around them are only functions and documentation tests without [`NOT_SOFT`] flags, and
    /// whose macro calls implement no trait.
    fn soft(&self, path: &str, it: &Item, seeds: &[Seed]) -> bool {
        let Some(file) = self.file(path) else {
            return false;
        };
        let words = it
            .signature
            .split(|c: char| !c.is_alphanumeric() && c != '_');
        let plain =
            it.kind == Kind::Fn && !it.generated && !words.into_iter().any(|w| w == "const");
        let layout = self.layout();
        let code = self.crates_of(file).next().is_some()
            && self.file_macro_package[file as usize] == NONE
            && self
                .crates_of(file)
                .all(|c| layout.crates[c as usize].kind != TargetKind::Build);
        let m = self.marks(file);
        let unit_ok = |local: u32| {
            let mut at = local;
            loop {
                let u = &m.units[at as usize];
                if u.flags & NOT_SOFT != 0 {
                    return false;
                }
                match u.parent {
                    NONE => return true,
                    p => at = p,
                }
            }
        };
        let kinds = seeds.iter().all(|s| {
            let (_, local) = self.place(s.unit);
            let u = &m.units[local as usize];
            matches!(u.kind, UnitKind::Fn | UnitKind::Doc) && unit_ok(local)
        });
        // A macro called in the body may implement a trait for all code to see.
        let mut seen = Vec::new();
        let impls = m
            .toks
            .iter()
            .filter(|t| t.at >= it.start && t.at < it.end)
            .any(|t| {
                let text = m.name(t.name);
                let called = t.class == Class::Macro || t.flags & marks::BANG != 0;
                REGISTERS.contains(&text) || (called && self.macro_named(text, &mut seen).impls)
            });
        plain && code && !seeds.is_empty() && kinds && !impls
    }

    /// Whether the item's unit has a `#[cfg]`, and then what its change reaches.
    fn cfg_item(&self, path: &str, it: &Item) -> Option<Reach> {
        let file = self.file(path)?;
        let m = self.marks(file);
        let unit = m
            .units
            .iter()
            .find(|u| u.start == it.start && u.end == it.end)?;
        (unit.flags & marks::CFG != 0).then(|| self.reach_of(path))
    }

    /// Seeds the documentation units of the file's module: its inner documentation.
    fn seed_inner_docs(&self, path: &str, seeds: &mut Vec<Seed>) {
        let Some(file) = self.file(path) else { return };
        let m = self.marks(file);
        let docs = m.units.iter().enumerate();
        let docs = docs.filter(|(_, u)| u.parent == 0 && u.flags & marks::INNER_DOC != 0);
        seeds.extend(docs.map(|(i, _)| Seed {
            unit: self.global(file, i as u32),
            why: SeedWhy::Changed,
        }));
    }

    /// Seeds the file-level macro call at a line, if there is one.
    fn seed_line(&self, path: &str, line: u32, seeds: &mut Vec<Seed>) -> bool {
        let Some(file) = self.file(path) else {
            return false;
        };
        let m = self.marks(file);
        let found = m.units.iter().position(|u| {
            u.kind == UnitKind::MacroCall
                && u.parent == 0
                && m.line(u.start) <= line
                && line <= m.line(u.end.saturating_sub(1))
        });
        if let Some(u) = found {
            seeds.push(Seed {
                unit: self.global(file, u as u32),
                why: SeedWhy::Changed,
            });
        }
        found.is_some()
    }

    /// A `use` that changed can change what its name means where the import is seen: in the
    /// module's files for a private one, in the crate's for a restricted one, and for a
    /// public one also in the crates that depend on it. Every unit there that has the name
    /// is seeded; for a glob, every unit.
    fn seed_use(&self, path: &str, u: &UseEdge, seeds: &mut Vec<Seed>) {
        let Some(file) = self.file(path) else { return };
        let name = match (&u.alias, u.glob) {
            (_, true) => None,
            (Some(alias), _) => Some(alias.as_str()),
            (None, _) => u.path.rsplit("::").next(),
        };
        let name = name.map(|n| n.strip_prefix("r#").unwrap_or(n));
        let modules = &self.world.laid.modules;
        let layout = self.layout();
        // The files where the import is seen.
        let mut files: Vec<u32> = Vec::new();
        let crates: Vec<u32> = self.crates_of(file).collect();
        if u.vis.is_empty() {
            // The modules under the file's, in each crate.
            let from = self.roots.partition_point(|r| r.0 < file);
            let mine = self.roots[from..].iter().take_while(|r| r.0 == file);
            let mut under: Vec<u32> = mine.map(|r| r.1).collect();
            let mut next = 0;
            while next < under.len() {
                let kids = modules.iter().enumerate();
                let kids = kids.filter(|(_, k)| k.parent == under[next] && k.decl.file != NONE);
                let kids = kids.map(|(i, _)| i as u32);
                let kids: Vec<u32> = kids.filter(|k| !under.contains(k)).collect();
                under.extend(kids);
                next += 1;
            }
            files.extend(under.iter().map(|&k| modules[k as usize].file));
            files.push(file);
        } else {
            let mut packages: Vec<u32> = Vec::new();
            if u.vis == "pub" {
                let of = crates.iter().map(|&c| layout.crates[c as usize].package);
                let hit = layout.dependents(&of.collect::<Vec<u32>>());
                packages.extend((0..hit.len() as u32).filter(|&p| hit[p as usize]));
            }
            for m in modules {
                let package = layout.crates[m.krate as usize].package;
                if crates.contains(&m.krate) || packages.contains(&package) {
                    files.push(m.file);
                }
            }
            files.push(file);
        }
        files.sort_unstable();
        files.dedup();
        for f in files {
            let m = self.marks(f);
            let sym = match name {
                Some(n) => match m.sym(n) {
                    Some(sym) => Some(sym),
                    None => continue,
                },
                None => None,
            };
            let mut units: Vec<u32> = match sym {
                Some(sym) => {
                    let toks = m.toks_named(sym).iter().map(|t| m.unit_at(t.at));
                    let docs = m.doc_toks.iter().filter(|d| d.0 == sym).map(|d| d.1);
                    toks.chain(docs).collect()
                }
                None => (0..m.units.len() as u32).collect(),
            };
            units.sort_unstable();
            units.dedup();
            seeds.extend(units.into_iter().map(|u| Seed {
                unit: self.global(f, u),
                why: SeedWhy::Import,
            }));
        }
    }
}

impl Scoped {
    pub fn walk(mut self) -> Cone {
        let tables = take(&mut self.sides.old.tables);
        let (old, tables) = Walk::new(&self.sides.old, tables).run(&self.old_seeds);
        self.sides.old.tables = tables;
        let tables = take(&mut self.sides.new.tables);
        let (new, tables) = Walk::new(&self.sides.new, tables).run(&self.new_seeds);
        self.sides.new.tables = tables;
        Cone {
            scoped: self,
            old,
            new,
        }
    }
}

/// What to run of one test target.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum What {
    /// Every test of the target.
    All,
    /// The tests whose name starts with this module path: a macro call there may declare
    /// tests.
    Under(String),
    /// The test of this name, and the tests that an attribute macro makes of it
    /// (`name::case_1`).
    Test(String),
}

impl What {
    /// As `tests` prints it: `(all)`, `module::*` or the test's name.
    pub fn text(&self) -> String {
        match self {
            What::Test(n) => n.clone(),
            What::Under(m) if !m.is_empty() => format!("{m}::*"),
            _ => "(all)".to_string(),
        }
    }
}

/// A target that `cargo test` runs.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bin {
    Lib,
    Bin(String),
    Test(String),
    Bench(String),
    Example(String),
    /// The documentation tests of the library.
    Doc,
}

/// One selected test, group of tests or target.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pick {
    pub package: String,
    pub bin: Bin,
    pub what: What,
    pub certain: bool,
    /// Where the test is, or what selects the target.
    pub place: String,
    /// The chain from the test to a change, or the reason.
    pub reason: String,
    /// The kinds of step on the chain that are not exact: bits of [`CAUSES`].
    pub why: u32,
}

/// A pick before its text: what it selects, and where its chain starts.
struct Found {
    package: String,
    bin: Bin,
    what: What,
    certain: bool,
    /// The unit is of the new side.
    new_side: bool,
    at: At,
}

/// Where the chain of a [`Found`] starts.
enum At {
    /// A reached unit that is a test or holds tests.
    Test(u32),
    /// The reached `main` of a binary that an integration test target, at this root, can
    /// run.
    Binary(u32, String),
}

/// A package of which everything runs.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Whole {
    pub package: String,
    pub widen: Widen,
}

pub struct Selection {
    pub cone: Cone,
    /// Sorted. A package in `whole` has no picks.
    pub picks: Vec<Pick>,
    pub whole: Vec<Whole>,
    /// Every package of the new revision is selected.
    pub all: Option<Widen>,
}

/// Foreign macros that declare only items whose names their tokens hold, and no tests.
const PLAIN_MACROS: &[&str] = &[
    "assert_eq_size",
    "assert_impl_all",
    "assert_not_impl_any",
    "bitflags",
    "cfg_if",
    "const_assert",
    "const_assert_eq",
    "criterion_group",
    "criterion_main",
    "declare_id",
    "delegate",
    "lazy_static",
    "pin_project",
    "sol",
    "task_local",
    "thread_local",
];

/// The macros of the standard library and of the most common crates that expand to
/// expressions or statements: none declares a test.
const STD_MACROS: &[&str] = &[
    "addr_of",
    "anyhow",
    "assert",
    "assert_eq",
    "assert_matches",
    "assert_ne",
    "bail",
    "cfg",
    "column",
    "compile_error",
    "concat",
    "dbg",
    "debug",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "ensure",
    "env",
    "eprint",
    "eprintln",
    "error",
    "eyre",
    "file",
    "format",
    "format_args",
    "include_bytes",
    "include_str",
    "info",
    "join",
    "json",
    "line",
    "matches",
    "module_path",
    "option_env",
    "panic",
    "pin",
    "print",
    "println",
    "ready",
    "select",
    "stringify",
    "todo",
    "trace",
    "try_join",
    "unimplemented",
    "unreachable",
    "vec",
    "warn",
    "write",
    "writeln",
];

/// The identifiers in the tokens of a macro that make it one that may declare tests.
const TEST_WORDS: &[&str] = &[
    "test",
    "bench",
    "rstest",
    "test_case",
    "proptest",
    "quickcheck",
];

/// The identifiers in the tokens of a macro that make it one that may register code that runs
/// without being named: attributes of startup code, and the common registries.
const REGISTERS: &[&str] = &[
    "ctor",
    "dtor",
    "used",
    "link_section",
    "global_allocator",
    "no_mangle",
    "export_name",
    "submit",
    "distributed_slice",
];

/// Macros that build names: what they declare is not written in their tokens.
const NAME_MACROS: &[&str] = &["paste", "concat_idents", "seq", "duplicate", "item"];

/// What a macro call may do that its tokens do not show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MacroTraits {
    /// It may declare tests.
    tests: bool,
    /// It may declare items under names that are not written: a macro of another crate
    /// that is not known, or one that builds names.
    names: bool,
    /// It may implement a trait or register code that runs without being named: its tokens
    /// have `impl` or a registering attribute, or it is a macro of another crate that is not
    /// known.
    impls: bool,
}

impl Side {
    /// What the macro call `unit` may do: from its own tokens, and from the definitions of
    /// its macro in the repository.
    fn macro_call(&self, unit: u32) -> MacroTraits {
        *self.memo.macros[unit as usize].get_or_init(|| self.find_macro_call(unit))
    }

    fn find_macro_call(&self, unit: u32) -> MacroTraits {
        let (file, local) = self.place(unit);
        let m = self.marks(file);
        let u = &m.units[local as usize];
        let name = if u.name == NONE { "" } else { m.name(u.name) };
        // A macro imported under another name is the macro of its own name.
        let sym = (u.name != NONE).then_some(u.name);
        let from = m.aliases.partition_point(|a| Some(a.0) < sym);
        let original = m.aliases[from..]
            .iter()
            .take_while(|a| Some(a.0) == sym)
            .next();
        let name = original.map_or(name, |a| m.name(a.1));
        let mut seen = Vec::new();
        let mut traits = self.macro_named(name, &mut seen);
        self.macro_tokens(unit, &mut seen, &mut traits);
        // In an impl or a trait a macro declares associated items only: no test, no impl.
        if self.associated(unit) {
            (traits.tests, traits.impls) = (false, false);
        }
        traits
    }

    /// Whether a unit is an item of an impl or a trait.
    fn associated(&self, unit: u32) -> bool {
        let (file, local) = self.place(unit);
        let m = self.marks(file);
        let parent = m.units.get(m.units[local as usize].parent as usize);
        parent.is_some_and(|p| matches!(p.kind, UnitKind::Impl | UnitKind::Trait))
    }

    /// Adds what the tokens of a macro call or definition show.
    fn macro_tokens(&self, unit: u32, seen: &mut Vec<String>, traits: &mut MacroTraits) {
        let (file, local) = self.place(unit);
        let m = self.marks(file);
        let u = &m.units[local as usize];
        traits.impls |= u.flags & marks::HAS_IMPL != 0;
        for t in m.toks.iter().filter(|t| t.at >= u.start && t.at < u.end) {
            let text = m.name(t.name);
            traits.tests |= TEST_WORDS.contains(&text);
            traits.impls |= REGISTERS.contains(&text);
            if t.flags & marks::BANG != 0 {
                traits.names |= NAME_MACROS.contains(&text);
                let inner = self.macro_named(text, seen);
                traits.tests |= inner.tests;
                traits.impls |= inner.impls;
            }
        }
    }

    /// What the macros named `name` may do. A name with no definition in the repository
    /// that is not a known macro may do anything.
    fn macro_named(&self, name: &str, seen: &mut Vec<String>) -> MacroTraits {
        let mut traits = MacroTraits::default();
        if STD_MACROS.contains(&name) || PLAIN_MACROS.contains(&name) {
            return traits;
        }
        if seen.iter().any(|s| s == name) {
            return traits;
        }
        seen.push(name.to_string());
        let hash = id_hash(name);
        let from = self.definers.partition_point(|d| d.0 < hash);
        let named = self.definers[from..].iter().take_while(|d| d.0 == hash);
        let defs: Vec<u32> = named
            .map(|d| d.1)
            .filter(|&d| {
                let (u, m) = (self.unit(d), self.marks(self.place(d).0));
                u.kind == UnitKind::MacroDef && u.name != NONE && m.name(u.name) == name
            })
            .collect();
        if defs.is_empty() {
            return MacroTraits {
                tests: true,
                names: true,
                impls: true,
            };
        }
        for d in defs {
            self.macro_tokens(d, seen, &mut traits);
        }
        traits
    }

    /// The chain of units from `unit` to a change, as text.
    pub fn chain_text(&self, reached: &Reached, unit: u32) -> String {
        let mut parts = Vec::new();
        let mut at = unit;
        while parts.len() < 32 {
            parts.push(self.unit_path(at).to_string());
            match reached.next[at as usize] {
                NONE => return parts.join(" -> "),
                next => at = next,
            }
        }
        parts.push("..".to_string());
        parts.join(" -> ")
    }

    /// The kinds of step on the chain from `unit` to a change that are not exact: bits of
    /// [`CAUSES`].
    fn chain_why(&self, reached: &Reached, unit: u32) -> u32 {
        let mut why = 0;
        let mut at = unit;
        for _ in 0..self.units() {
            why |= match reached.step[at as usize] {
                Step::Name(_, reason) => 1 << reason as u32,
                Step::Implicit => 1 << IMPLICIT,
                Step::Generated => 1 << GENERATED,
                Step::Exported => 1 << EXPORTED,
                Step::Reads => 1 << READS,
                Step::Expands => 1 << EXPANDS,
                Step::Seed if reached.level[at as usize] == Level::Possible => 1 << IMPORT,
                Step::Seed | Step::Exact(_) | Step::Inside => 0,
            };
            match reached.next[at as usize] {
                NONE => break,
                next => at = next,
            }
        }
        why
    }

    /// Adds the picks of the units that one side's walk reached, and the widenings of the
    /// reached units that select packages.
    fn pick(
        &self,
        reached: &Reached,
        new_side: bool,
        picks: &mut Vec<Found>,
        widened: &mut Vec<(Widen, Reach, bool)>,
    ) {
        let layout = self.layout();
        // The packages with a binary whose `main` is reached, each with that `main`: their
        // integration tests can run the binary.
        let mut runs: Vec<(u32, u32)> = Vec::new();
        // The packages that a reached build script or procedural macro has widened.
        let mut built: Vec<u32> = Vec::new();
        // Whether units in crates name a file in no crate.
        let read = |file: u32| !self.readers(file).is_empty();
        for unit in 0..self.units() {
            let level = reached.level[unit as usize];
            if level == Level::No {
                continue;
            }
            let (file, local) = self.place(unit);
            let m = self.marks(file);
            let u = &m.units[local as usize];
            let path = &self.world.files()[file as usize].path;
            let crates = self.module_paths(file);
            if u.flags & marks::STARTUP != 0 {
                let w = Widen::Startup(self.unit_path(unit).to_string());
                widened.push((w, self.reach_of(path), new_side));
            }
            let mut tests = u.flags & marks::TEST != 0;
            if u.kind == UnitKind::MacroCall {
                let traits = self.macro_call(unit);
                tests |= traits.tests;
                // An associated item that a macro declares reaches whoever names the impl.
                if traits.names && !self.associated(unit) {
                    let w = Widen::Foreign(self.unit_path(unit).to_string());
                    widened.push((w, self.reach_of(path), new_side));
                }
            }
            for (krate, _) in crates {
                let c = &layout.crates[*krate as usize];
                // A test of a procedural macro does not change what the macro writes.
                let builds = c.kind == TargetKind::Build
                    || (layout.packages[c.package as usize].proc_macro && !self.test_code(unit));
                if builds && !built.contains(&c.package) {
                    built.push(c.package);
                    let w = Widen::Builds(self.unit_path(unit).to_string());
                    widened.push((w, Reach::Dependents(c.package), new_side));
                }
            }
            let main = u.kind == UnitKind::Fn
                && u.parent == 0
                && u.name != NONE
                && m.name(u.name) == "main";
            let doc = u.kind == UnitKind::Doc;
            let code = matches!(u.kind, UnitKind::Fn | UnitKind::MacroCall);
            // A test in a file that no crate holds has no name to select it by, unless units in
            // crates name the file: the walk goes on to them.
            if crates.is_empty() && (tests || doc) && !read(file) {
                let w = Widen::NoCrate(path.clone());
                widened.push((w, self.reach_of(path), new_side));
                continue;
            }
            for (krate, modules) in crates {
                let c = &layout.crates[*krate as usize];
                let Some(bin) = Bin::of(c) else { continue };
                let mut push = |bin: Bin, what: What| {
                    picks.push(Found {
                        package: layout.packages[c.package as usize].name.clone(),
                        bin,
                        what,
                        certain: level == Level::Certain,
                        new_side,
                        at: At::Test(unit),
                    })
                };
                let under = || {
                    let mut name = modules.clone();
                    name.extend(self.inline_mods(unit));
                    name
                };
                match c.kind {
                    TargetKind::Bin if main && c.root == *path => runs.push((c.package, unit)),
                    // A target with a `main` of its own runs as a whole, and so does a
                    // bench: its functions are not tests with names.
                    TargetKind::Test if main && c.root == *path => push(bin.clone(), What::All),
                    TargetKind::Bench if code => push(bin.clone(), What::All),
                    _ => {}
                }
                if doc && c.kind == TargetKind::Lib {
                    let mut name = modules.clone();
                    name.extend(self.doc_scope(unit));
                    push(Bin::Doc, What::Under(name.join("::")));
                }
                if !tests {
                    continue;
                }
                let mut name = under();
                match u.kind {
                    // An attribute macro may add tests of other names to the module.
                    UnitKind::Fn if u.flags & marks::ATTR_MACRO != 0 => {
                        push(bin, What::Under(name.join("::")))
                    }
                    UnitKind::Fn | UnitKind::Mod => {
                        name.push(m.name(u.name).to_string());
                        let name = name.join("::");
                        push(
                            bin,
                            match u.kind {
                                UnitKind::Fn => What::Test(name),
                                _ => What::Under(name),
                            },
                        )
                    }
                    // An impl or a macro call: the tests of the module around it.
                    _ => push(bin, What::Under(name.join("::"))),
                }
            }
        }
        runs.sort_unstable();
        runs.dedup_by_key(|r| r.0);
        for (package, unit) in runs {
            let tests = layout.crates.iter().filter(|c| c.package == package);
            for c in tests.filter(|c| c.kind == TargetKind::Test) {
                picks.push(Found {
                    package: layout.packages[package as usize].name.clone(),
                    bin: Bin::Test(c.target.clone()),
                    what: What::All,
                    certain: false,
                    new_side,
                    at: At::Binary(unit, c.root.clone()),
                });
            }
        }
    }
}

impl Cone {
    /// Picks the tests that reach a change, on either side, and the packages that a
    /// widening selects.
    pub fn select(self) -> Selection {
        let sides = &self.scoped.sides;
        let mut picks: Vec<Found> = Vec::new();
        let mut whole: Vec<Whole> = Vec::new();
        let mut all: Option<Widen> = None;
        let mut widened = self.scoped.widened.clone();
        // The new side first: of two equal picks, the one with its reason is kept.
        sides.new.pick(&self.new, true, &mut picks, &mut widened);
        sides.old.pick(&self.old, false, &mut picks, &mut widened);
        widened.sort();
        widened.dedup();
        for (widen, reach, new_side) in &widened {
            let layout = if *new_side { &sides.new } else { &sides.old }.layout();
            match reach {
                Reach::All => {
                    all.get_or_insert_with(|| widen.clone());
                }
                Reach::Dependents(p) => {
                    let hit = layout.dependents(&[*p]);
                    for (i, _) in hit.iter().enumerate().filter(|(_, h)| **h) {
                        whole.push(Whole {
                            package: layout.packages[i].name.clone(),
                            widen: widen.clone(),
                        });
                    }
                }
            }
        }
        // Only what the new revision has can run.
        let new = sides.new.layout();
        let target = |p: &Found| {
            new.crates.iter().any(|c| {
                new.packages[c.package as usize].name == p.package
                    && match &p.bin {
                        Bin::Doc | Bin::Lib => c.kind == TargetKind::Lib,
                        Bin::Bin(n) => c.kind == TargetKind::Bin && &c.target == n,
                        Bin::Test(n) => c.kind == TargetKind::Test && &c.target == n,
                        Bin::Bench(n) => c.kind == TargetKind::Bench && &c.target == n,
                        Bin::Example(n) => c.kind == TargetKind::Example && &c.target == n,
                    }
            })
        };
        // Only the members of the root workspace run from the root.
        let member = |name: &str| new.packages.iter().any(|p| p.member && p.name == name);
        whole.retain(|w| member(&w.package));
        whole.sort();
        whole.dedup_by(|b, a| a.package == b.package);
        picks.retain(|p| {
            target(p) && member(&p.package) && !whole.iter().any(|w| w.package == p.package)
        });
        // One pick per test, a certain one before a possible one; a whole target and a
        // module before the tests that they hold. A possible pick does not hide a certain
        // one: the certain test stays listed as certain.
        picks.sort_by(|a, b| {
            (&a.package, &a.bin, &a.what, !a.certain)
                .cmp(&(&b.package, &b.bin, &b.what, !b.certain))
        });
        picks.dedup_by(|b, a| (&a.package, &a.bin, &a.what) == (&b.package, &b.bin, &b.what));
        let mut kept: Vec<Found> = Vec::new();
        // Where the kept picks of the package and binary of `p` start: only they can hide it.
        let mut group = 0;
        for p in picks {
            if kept
                .get(group)
                .is_some_and(|k| (&k.package, &k.bin) != (&p.package, &p.bin))
            {
                group = kept.len();
            }
            let hidden = |k: &Found| {
                covers(&k.package, &k.bin, &k.what, &p.package, &p.bin, &p.what)
                    && k.certain >= p.certain
            };
            if !kept[group..].iter().any(hidden) {
                kept.push(p);
            }
        }
        if all.is_some() {
            kept.clear();
            whole.clear();
        }
        // Only a kept pick needs its text.
        let picks = kept.into_iter().map(|f| f.tell(&self)).collect();
        Selection {
            cone: self,
            picks,
            whole,
            all,
        }
    }
}

impl Selection {
    /// The targets and tests that the changes reach with the soft changes of `ruled_out` left
    /// out, at any level: what per-test coverage cannot narrow.
    pub fn hard(&mut self, ruled_out: &[bool]) -> Vec<(String, Bin, What)> {
        let scoped = &mut self.cone.scoped;
        let (mut found, mut widened) = (Vec::new(), Vec::new());
        let sides = [
            (
                &mut scoped.sides.old,
                &scoped.old_seeds,
                &scoped.old_soft,
                false,
            ),
            (
                &mut scoped.sides.new,
                &scoped.new_seeds,
                &scoped.new_soft,
                true,
            ),
        ];
        for (side, seeds, soft, new_side) in sides {
            let soft_only = |unit: u32| {
                let from = soft.partition_point(|x| x.0 < unit);
                let mut of = soft[from..].iter().take_while(|x| x.0 == unit).peekable();
                of.peek().is_some() && of.all(|x| ruled_out[x.1 as usize])
            };
            let hard: Vec<Seed> = seeds
                .iter()
                .filter(|s| !soft_only(s.unit))
                .copied()
                .collect();
            let tables = take(&mut side.tables);
            let (reached, tables) = Walk::new(side, tables).run(&hard);
            side.tables = tables;
            side.pick(&reached, new_side, &mut found, &mut widened);
        }
        found
            .into_iter()
            .map(|f| (f.package, f.bin, f.what))
            .collect()
    }
}

impl Pick {
    /// Whether this pick runs every test that `what` selects in `package` and `bin`.
    pub fn covers(&self, package: &str, bin: &Bin, what: &What) -> bool {
        covers(&self.package, &self.bin, &self.what, package, bin, what)
    }
}

/// Whether a pick of `what` in `package` and `bin` runs every test that `of` selects in
/// `of_package` and `of_bin`.
pub fn covers(
    package: &str,
    bin: &Bin,
    what: &What,
    of_package: &str,
    of_bin: &Bin,
    of: &What,
) -> bool {
    (package, bin) == (of_package, of_bin)
        && match (what, of) {
            (What::All, _) => true,
            (What::Under(m), What::Under(n) | What::Test(n)) => {
                m.is_empty() || n == m || under(n, m)
            }
            // A test pick runs the test and the tests that an attribute macro makes of it.
            (What::Test(m), What::Test(n)) => n == m || under(n, m),
            _ => false,
        }
}

/// Whether the test path `n` is under the module or test `m`.
fn under(n: &str, m: &str) -> bool {
    n.strip_prefix(m).is_some_and(|r| r.starts_with("::"))
}

impl Found {
    /// The pick with its place and the chain that reaches it.
    fn tell(self, cone: &Cone) -> Pick {
        let sides = &cone.scoped.sides;
        let (side, reached) = match self.new_side {
            true => (&sides.new, &cone.new),
            false => (&sides.old, &cone.old),
        };
        let (place, reason, why) = match self.at {
            At::Test(unit) => {
                let chain = side.chain_text(reached, unit);
                let reason = match self.new_side {
                    true => chain,
                    false => format!("before the change: {chain}"),
                };
                let (file, local) = side.place(unit);
                let m = side.marks(file);
                let path = &side.world.files()[file as usize].path;
                let place = format!("{path}:{}", m.line(m.units[local as usize].name_at));
                (place, reason, side.chain_why(reached, unit))
            }
            At::Binary(unit, root) => {
                let chain = side.chain_text(reached, unit);
                let reason = format!("an integration test can run the binary: {chain}");
                (
                    root,
                    reason,
                    side.chain_why(reached, unit) | 1 << RUNS_BINARY,
                )
            }
        };
        Pick {
            package: self.package,
            bin: self.bin,
            what: self.what,
            certain: self.certain,
            place,
            reason,
            why,
        }
    }
}

impl Bin {
    /// The target of a crate that `cargo test` runs; none for a build script.
    fn of(c: &Crate) -> Option<Bin> {
        Some(match c.kind {
            TargetKind::Lib => Bin::Lib,
            TargetKind::Bin => Bin::Bin(c.target.clone()),
            TargetKind::Test => Bin::Test(c.target.clone()),
            TargetKind::Bench => Bin::Bench(c.target.clone()),
            TargetKind::Example => Bin::Example(c.target.clone()),
            TargetKind::Build => return None,
        })
    }

    /// The flag of `cargo test` that selects the target.
    fn cargo_flag(&self) -> String {
        match self {
            Bin::Lib => "--lib".to_string(),
            Bin::Doc => "--doc".to_string(),
            Bin::Bin(n) => format!("--bin {n}"),
            Bin::Test(n) => format!("--test {n}"),
            Bin::Bench(n) => format!("--bench {n}"),
            Bin::Example(n) => format!("--example {n}"),
        }
    }

    /// The nextest predicate that selects the target, or `None` for one that nextest does
    /// not run.
    fn nextest(&self) -> Option<String> {
        Some(match self {
            Bin::Lib => "(kind(=lib) | kind(=proc-macro))".to_string(),
            Bin::Bin(n) => format!("kind(=bin) & binary(={n})"),
            Bin::Test(n) => format!("kind(=test) & binary(={n})"),
            Bin::Example(n) => format!("kind(=example) & binary(={n})"),
            Bin::Bench(_) | Bin::Doc => return None,
        })
    }

    pub fn text(&self) -> String {
        match self {
            Bin::Lib => "lib".to_string(),
            Bin::Doc => "doc".to_string(),
            Bin::Bin(n) => format!("bin {n}"),
            Bin::Test(n) => format!("test {n}"),
            Bin::Bench(n) => format!("bench {n}"),
            Bin::Example(n) => format!("example {n}"),
        }
    }
}

impl Selection {
    /// A nextest filter expression for the selection: `cargo nextest run -E '<this>'`.
    /// Nextest runs no documentation tests and no benches; [`Selection::cargo`] has those.
    pub fn nextest(&self) -> String {
        self.nextest_without(&[])
    }

    /// [`Selection::nextest`] without the tests named in `dropped[i]` for pick `i`.
    pub fn nextest_without(&self, dropped: &[Vec<String>]) -> String {
        if self.all.is_some() {
            return "all()".to_string();
        }
        let mut terms: Vec<String> = self
            .whole
            .iter()
            .map(|w| format!("package(={})", w.package))
            .collect();
        for (i, p) in self.picks.iter().enumerate() {
            let Some(bin) = p.bin.nextest() else { continue };
            let d = dropped.get(i).map_or(&[][..], |d| &d[..]);
            let test = match &p.what {
                What::All => String::new(),
                What::Under(m) if m.is_empty() => String::new(),
                What::Under(m) => format!(" & test(/^{m}::/)"),
                // Without the test itself the filter shrinks, so it never outgrows the
                // selection's: one argument holds at most 128 KiB on Linux.
                What::Test(n) if d.contains(n) => format!(" & test(/^{n}::/)"),
                What::Test(n) => format!(" & (test(={n}) | test(/^{n}::/))"),
            };
            let names: Vec<String> = (d.iter())
                .filter(|n| !matches!(&p.what, What::Test(t) if t == *n))
                .map(|n| format!("test(={n})"))
                .collect();
            let skip = match names.is_empty() {
                true => String::new(),
                false => format!(" & !({})", names.join(" | ")),
            };
            terms.push(format!("(package(={}) & {bin}{test}{skip})", p.package));
        }
        match terms.is_empty() {
            true => "none()".to_string(),
            false => terms.join(" | "),
        }
    }

    /// The `cargo` commands that run the selection: per package, one for the targets that
    /// run as a whole, one for the tests by name, one for the documentation tests, and one
    /// per bench. A name filter of `cargo test` matches any test that contains it.
    pub fn cargo(&self) -> Vec<String> {
        self.cargo_without(&[])
    }

    /// [`Selection::cargo`] without the picks of a single test that `dropped` names: a name
    /// filter of `cargo test` cannot leave out the tests of a module.
    pub fn cargo_without(&self, dropped: &[Vec<String>]) -> Vec<String> {
        if self.all.is_some() {
            return vec!["cargo test --workspace".to_string()];
        }
        let mut out: Vec<String> = self
            .whole
            .iter()
            .map(|w| format!("cargo test -p {}", w.package))
            .collect();
        let gone = |i: usize, p: &Pick| match &p.what {
            What::Test(n) => dropped.get(i).is_some_and(|d| d.contains(n)),
            _ => false,
        };
        let picks: Vec<&Pick> = (self.picks.iter().enumerate())
            .filter(|(i, p)| !gone(*i, p))
            .map(|(_, p)| p)
            .collect();
        for group in picks.chunk_by(|a, b| a.package == b.package) {
            let package = &group[0].package;
            // `(whole targets, targets with filters, filters)` for the tests, then the same
            // for the documentation tests.
            let mut runs = [(Vec::new(), Vec::new(), Vec::new()), Default::default()];
            for p in group {
                let filter = match &p.what {
                    What::All => None,
                    What::Under(m) if m.is_empty() => None,
                    // rustdoc names a test `<file> - <item path> (line <n>)`.
                    What::Under(m) if p.bin == Bin::Doc => Some(m.clone()),
                    What::Under(m) => Some(format!("{m}::")),
                    What::Test(n) => Some(n.clone()),
                };
                if let Bin::Bench(_) = p.bin {
                    out.push(format!("cargo bench -p {package} {}", p.bin.cargo_flag()));
                    continue;
                }
                let run = &mut runs[usize::from(p.bin == Bin::Doc)];
                let flag = p.bin.cargo_flag();
                match filter {
                    None => run.0.push(flag),
                    Some(f) => {
                        run.1.push(flag);
                        run.2.push(f);
                    }
                }
            }
            for (mut whole, mut flags, mut filters) in runs {
                whole.dedup();
                flags.retain(|f| !whole.contains(f));
                flags.dedup();
                filters.sort_unstable();
                filters.dedup();
                if !whole.is_empty() {
                    out.push(format!("cargo test -p {package} {}", whole.join(" ")));
                }
                if !flags.is_empty() {
                    let filters: Vec<String> = filters.iter().map(|f| format!("'{f}'")).collect();
                    out.push(format!(
                        "cargo test -p {package} {} -- {}",
                        flags.join(" "),
                        filters.join(" ")
                    ));
                }
            }
        }
        out
    }
}

/// The causes of a possible selection, for the census of `--stats`: a name step for each
/// [`Reason`], then the other steps that are not exact.
pub const CAUSES: [&str; 29] = [
    "name: qualified path",
    "name: generic parameter or local",
    "name: several definitions",
    "name: macro in scope",
    "name: macro arguments",
    "name: unknown glob import",
    "name: external glob import",
    "name: name not found",
    "name: module file not found",
    "name: trait or derived item",
    "name: type alias",
    "name: self type",
    "name: dependency not found",
    "name: manifest not read",
    "name: edition 2015",
    "name: file in no crate",
    "name: method call",
    "name: restricted visibility",
    "name: differs between crates",
    "name: imports nest too deeply",
    "name: named as a value, not called",
    "name: operator",
    "trait impl header",
    "macro call tokens",
    "exported name",
    "import or named file changed",
    "integration test runs the binary",
    "names a file in no crate",
    "procedural macro expansion",
];
const IMPLICIT: u32 = 22;
const GENERATED: u32 = 23;
const EXPORTED: u32 = 24;
const IMPORT: u32 = 25;
const RUNS_BINARY: u32 = 26;
const READS: u32 = 27;
const EXPANDS: u32 = 28;

/// The test functions of the new revision's member packages, and why the selection runs
/// them: for `--stats`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Census {
    pub tests: u64,
    pub selected: u64,
    /// `(cause, tests)`, sorted by cause. A test counts once under each cause on its chain;
    /// `exact` when every step resolves.
    pub causes: Vec<(&'static str, u64)>,
}

impl Selection {
    pub fn census(&self) -> Census {
        let side = &self.cone.scoped.sides.new;
        let layout = side.layout();
        let mut census = Census::default();
        let mut count = |cause: &'static str| match census.causes.iter_mut().find(|c| c.0 == cause)
        {
            Some(c) => c.1 += 1,
            None => census.causes.push((cause, 1)),
        };
        let (mut tests, mut selected) = (0, 0);
        for unit in 0..side.units() {
            let u = side.unit(unit);
            // A test function, or a macro call that may declare tests: one test each.
            let test = match u.kind {
                UnitKind::Fn => u.flags & marks::TEST != 0 && u.flags & marks::BENCH == 0,
                UnitKind::MacroCall => side.macro_call(unit).tests,
                _ => false,
            };
            if !test {
                continue;
            }
            let (file, _) = side.place(unit);
            let m = side.marks(file);
            for (krate, name) in side.module_paths(file) {
                let mut name = name.clone();
                let c = &layout.crates[*krate as usize];
                let package = &layout.packages[c.package as usize];
                let Some(bin) = Bin::of(c).filter(|_| package.member) else {
                    continue;
                };
                name.extend(side.inline_mods(unit));
                let what = match u.kind {
                    UnitKind::Fn => {
                        name.push(m.name(u.name).to_string());
                        What::Test(name.join("::"))
                    }
                    _ => What::Under(name.join("::")),
                };
                tests += 1;
                let whole = self.whole.iter().find(|w| w.package == package.name);
                let cause = self.all.as_ref().or(whole.map(|w| &w.widen));
                if let Some(widen) = cause {
                    selected += 1;
                    count(widen.cause());
                    continue;
                }
                // A certain pick before a possible one that also covers the test.
                let Some(p) = self
                    .picks
                    .iter()
                    .filter(|p| p.covers(&package.name, &bin, &what))
                    .min_by_key(|p| !p.certain)
                else {
                    continue;
                };
                selected += 1;
                if p.why == 0 {
                    count("exact");
                }
                for (bit, cause) in CAUSES.iter().enumerate() {
                    if p.why >> bit & 1 != 0 {
                        count(cause);
                    }
                }
            }
        }
        census.causes.sort_unstable();
        (census.tests, census.selected) = (tests, selected);
        census
    }
}

/// How a unit reaches the next one, as text.
pub fn step_text(side: &Side, unit: u32, step: Step) -> String {
    let (file, _) = side.place(unit);
    let m = side.marks(file);
    let path = &side.world.files()[file as usize].path;
    match step {
        Step::Seed => "changed".to_string(),
        Step::Exact(at) => format!("resolved at {path}:{}", m.line(at)),
        Step::Name(at, reason) => {
            format!("by name at {path}:{} ({})", m.line(at), reason.as_str())
        }
        Step::Implicit => "the header of a trait impl names it".to_string(),
        Step::Generated => "the tokens of a macro call name it".to_string(),
        Step::Inside => "its impl or trait".to_string(),
        Step::Exported => "an exported name".to_string(),
        Step::Reads => "it names the file".to_string(),
        Step::Expands => "it calls a procedural macro that may write the name".to_string(),
    }
}
