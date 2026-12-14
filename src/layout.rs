//! Crate layout of a revision, read from git objects: the `Cargo.toml` manifests of the tree
//! give the crates, their root files and their dependencies inside the repository. No build,
//! no checkout, no `cargo metadata`.
//!
//! Each target of a package is one crate: the library, each binary, test, example and bench,
//! and the build script. A dependency with a `path` (its own, or the workspace's for
//! `workspace = true`) names the library of the package in that directory. So does a
//! dependency that a `[patch]` table of the workspace root replaces with a path, if its version
//! requirement is a plain one that the package's version meets. Every other dependency is
//! external. A manifest that this reader cannot read makes its crates
//! [`Crate::opaque`]: their dependency names resolve to nothing.

use std::io;

use crate::{
    source::{EntryKind, ObjectId, ObjectSource},
    symtree::{deeper, join},
};

/// A `.rs` file or a `Cargo.toml` of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub path: String,
    pub blob: ObjectId,
}

/// The `.rs` files and the manifests under `tree`, sorted by path.
pub fn files<S: ObjectSource>(source: &mut S, tree: &str) -> io::Result<Vec<File>> {
    let mut out = Vec::new();
    walk(source, tree, "", 0, &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn walk<S: ObjectSource>(
    source: &mut S,
    tree: &str,
    prefix: &str,
    depth: usize,
    out: &mut Vec<File>,
) -> io::Result<()> {
    for e in source.tree(tree)? {
        let path = join(prefix, &e.name);
        match e.kind {
            EntryKind::Tree => walk(source, &e.id, &path, deeper(depth)?, out)?,
            EntryKind::Blob if e.name.ends_with(".rs") || e.name == MANIFEST => {
                out.push(File { path, blob: e.id })
            }
            EntryKind::Blob => {}
        }
    }
    Ok(())
}

const MANIFEST: &str = "Cargo.toml";

/// The blob at `path` under `tree`, if there is one.
pub fn blob_at<S: ObjectSource>(
    source: &mut S,
    tree: &str,
    path: &str,
) -> io::Result<Option<ObjectId>> {
    let mut at = tree.to_string();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        let Some(e) = source.tree(&at)?.into_iter().find(|e| e.name == part) else {
            return Ok(None);
        };
        match (e.kind, parts.peek().is_none()) {
            (EntryKind::Blob, true) => return Ok(Some(e.id)),
            (EntryKind::Tree, false) => at = e.id,
            _ => return Ok(None),
        }
    }
    Ok(None)
}

/// One package of a `Cargo.lock`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Locked {
    name: String,
    version: String,
    /// Empty for a package of the repository.
    source: String,
    checksum: String,
    /// As written: `name`, `name version` or `name version (source)`.
    deps: Vec<String>,
}

/// The packages of a `Cargo.lock`, sorted, or `None` if it does not parse.
fn lock_packages(text: &str) -> Option<Vec<Locked>> {
    let mut out: Vec<Locked> = Vec::new();
    for (table, key, value) in toml::parse(text)? {
        if table.first().map(String::as_str) != Some("package") {
            continue;
        }
        if key.is_empty() {
            out.push(Locked::default());
            continue;
        }
        let Some(p) = out.last_mut() else { continue };
        match (key[0].as_str(), value) {
            ("name", toml::Value::Str(v)) => p.name = v,
            ("version", toml::Value::Str(v)) => p.version = v,
            ("source", toml::Value::Str(v)) => p.source = v,
            ("checksum", toml::Value::Str(v)) => p.checksum = v,
            ("dependencies", toml::Value::Array(items)) => {
                p.deps = items.iter().filter_map(toml::Value::str).collect()
            }
            _ => {}
        }
    }
    out.sort_unstable_by(|a, b| {
        (&a.name, &a.version, &a.source).cmp(&(&b.name, &b.version, &b.source))
    });
    Some(out)
}

/// The packages of the repository whose dependencies in a `Cargo.lock` changed between two
/// versions of it: a package in their closure is new, gone or different. Sorted names, or
/// `None` if a version does not parse. A missing lockfile is an empty one.
pub fn lock_changed(old: Option<&str>, new: Option<&str>) -> Option<Vec<String>> {
    let read = |t: Option<&str>| t.map_or(Some(Vec::new()), lock_packages);
    let (old, new) = (read(old)?, read(new)?);
    let mut hit = Vec::new();
    for (lock, other) in [(&old, &new), (&new, &old)] {
        let changed: Vec<bool> = lock
            .iter()
            .map(|p| {
                other
                    .binary_search_by(|o| {
                        (&o.name, &o.version, &o.source).cmp(&(&p.name, &p.version, &p.source))
                    })
                    .map_or(true, |i| other[i] != *p)
            })
            .collect();
        for (i, p) in lock.iter().enumerate().filter(|(_, p)| p.source.is_empty()) {
            // The closure of the package, through any kind of dependency.
            let mut seen = vec![false; lock.len()];
            let mut todo = vec![i];
            let mut reached = false;
            while let Some(at) = todo.pop() {
                if std::mem::replace(&mut seen[at], true) {
                    continue;
                }
                reached |= changed[at];
                for dep in &lock[at].deps {
                    let mut parts = dep.split(' ');
                    let name = parts.next().unwrap_or("");
                    let version = parts.next();
                    let from = lock.partition_point(|q| q.name.as_str() < name);
                    let named = lock[from..].iter().take_while(|q| q.name == name);
                    let matching = named
                        .enumerate()
                        .filter(|(_, q)| version.is_none_or(|v| q.version == v));
                    todo.extend(matching.map(|(k, _)| from + k));
                }
            }
            if reached {
                hit.push(p.name.clone());
            }
        }
    }
    hit.sort_unstable();
    hit.dedup();
    Some(hit)
}

/// The keys of `[package]` that only describe it: no build reads them.
const DESCRIBES: &[&str] = &[
    "authors",
    "categories",
    "description",
    "documentation",
    "exclude",
    "homepage",
    "include",
    "keywords",
    "license",
    "license-file",
    "metadata",
    "publish",
    "readme",
    "repository",
];

/// What a change of a manifest can change: the keys of the workspace dependencies whose
/// entries changed, sorted, if nothing else changed but keys that describe the package.
/// `None` if a version does not parse or anything else changed.
pub fn manifest_changed(old: Option<&str>, new: Option<&str>) -> Option<Vec<String>> {
    let read = |t: Option<&str>| t.map_or(Some(Vec::new()), toml::parse);
    let (old, new) = (read(old)?, read(new)?);
    let mut deps = Vec::new();
    let differ = old.iter().filter(|e| !new.contains(e));
    for (table, key, _) in differ.chain(new.iter().filter(|e| !old.contains(e))) {
        let path: Vec<&str> = table.iter().chain(key).map(String::as_str).collect();
        match path.as_slice() {
            ["package", key, ..] if DESCRIBES.contains(key) => {}
            ["workspace", "metadata", ..] => {}
            ["workspace", "dependencies", name, ..] => deps.push(name.to_string()),
            _ => return None,
        }
    }
    deps.sort_unstable();
    deps.dedup();
    Some(deps)
}

/// The index of the file at `path` in a list that [`files`] gave.
pub fn find(files: &[File], path: &str) -> Option<usize> {
    files.binary_search_by(|f| f.path.as_str().cmp(path)).ok()
}

/// What cargo builds a crate as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TargetKind {
    Lib,
    Bin,
    Test,
    Example,
    Bench,
    /// The build script.
    Build,
}

/// A package: one manifest with a `[package]` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    /// The name as the manifest writes it, which `cargo -p` takes.
    pub name: String,
    /// The directory of the manifest, empty for the root of the tree.
    pub dir: String,
    /// The library is a procedural macro.
    pub proc_macro: bool,
    /// A member of the workspace at the root of the tree, which `cargo test` there runs:
    /// its nearest workspace is the root's, or there is none and it is the root package.
    pub member: bool,
    /// The version, also when the workspace gives it.
    pub version: Option<String>,
    /// The features that users can turn on: the keys of `[features]` and the optional
    /// dependencies that no feature names with `dep:`, sorted.
    pub features: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crate {
    /// The name that other crates use: the library name, with `_` for `-`.
    pub name: String,
    /// The path of the root file.
    pub root: String,
    pub lib: bool,
    /// Its package: an index into [`Layout::packages`].
    pub package: u32,
    pub kind: TargetKind,
    /// The name of the target, which `cargo --test` or `--bin` takes.
    pub target: String,
    /// Edition 2015, whose paths resolve by other rules: nothing in the crate is resolved.
    pub legacy: bool,
    /// The manifest could not be read in full: the crate's dependencies are unknown.
    pub opaque: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepTarget {
    /// The library crate with this index.
    Crate(u32),
    /// A crate outside the repository.
    External,
    /// A path dependency whose library was not found.
    Unknown,
}

/// A name in the extern prelude of a crate. `deps` is sorted by `(krate, name)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dep {
    pub krate: u32,
    pub name: String,
    pub target: DepTarget,
    /// The tables that list it: bits of [`NORMAL`], [`DEV`] and [`BUILD`].
    pub tables: u8,
}

/// `[dependencies]`, and the library of its own package for the other targets.
pub const NORMAL: u8 = 1;
/// `[dev-dependencies]`.
pub const DEV: u8 = 2;
/// `[build-dependencies]`.
pub const BUILD: u8 = 4;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub crates: Vec<Crate>,
    pub deps: Vec<Dep>,
    /// In the order of the manifests, which is the order of their crates.
    pub packages: Vec<Package>,
}

impl Layout {
    /// What `name` is in the extern prelude of `krate`, if it is there.
    pub fn dep(&self, krate: u32, name: &str) -> Option<DepTarget> {
        self.deps
            .binary_search_by(|d| (d.krate, d.name.as_str()).cmp(&(krate, name)))
            .ok()
            .map(|i| self.deps[i].target)
    }

    /// For each package, whether it is one of `seeds` or depends on one, through any
    /// dependency table and any number of steps.
    pub fn dependents(&self, seeds: &[u32]) -> Vec<bool> {
        let mut hit = vec![false; self.packages.len()];
        let mut todo: Vec<u32> = seeds.to_vec();
        // `(package of the library, package that depends on it)`, sorted.
        let mut users: Vec<(u32, u32)> = self
            .deps
            .iter()
            .filter_map(|d| match d.target {
                DepTarget::Crate(lib) => Some((
                    self.crates[lib as usize].package,
                    self.crates[d.krate as usize].package,
                )),
                _ => None,
            })
            .collect();
        users.sort_unstable();
        users.dedup();
        while let Some(p) = todo.pop() {
            if std::mem::replace(&mut hit[p as usize], true) {
                continue;
            }
            let from = users.partition_point(|u| u.0 < p);
            todo.extend(users[from..].iter().take_while(|u| u.0 == p).map(|u| u.1));
        }
        hit
    }

    /// The package whose directory holds `path`: the innermost one.
    pub fn package_of(&self, path: &str) -> Option<u32> {
        let inside = |dir: &str| dir.is_empty() || path.starts_with(&format!("{dir}/"));
        let found = self.packages.iter().enumerate();
        let found = found.filter(|(_, p)| inside(&p.dir));
        found
            .max_by_key(|(_, p)| p.dir.len())
            .map(|(i, _)| i as u32)
    }

    /// Reads the manifests among `files` and lays out the crates.
    pub fn read<S: ObjectSource>(source: &mut S, files: &[File]) -> io::Result<Layout> {
        let mut manifests = Vec::new();
        for f in files.iter().filter(|f| is_manifest(&f.path)) {
            let text = source.blob(&f.blob)?;
            let dir = f.path.strip_suffix(MANIFEST).expect("a manifest");
            let dir = dir.trim_end_matches('/').to_string();
            manifests.push((dir, Manifest::parse(&String::from_utf8_lossy(&text))));
        }
        Ok(lay_out(&manifests, files))
    }
}

fn is_manifest(path: &str) -> bool {
    path == MANIFEST || path.ends_with("/Cargo.toml")
}

/// A dependency entry of a manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DepEntry {
    key: String,
    package: Option<String>,
    path: Option<String>,
    version: Option<String>,
    workspace: bool,
    tables: u8,
    optional: bool,
}

/// A target with an explicit `path`, or the `[lib]` table.
/// The directories whose files cargo takes as targets, and the manifest key that turns each
/// off.
const AUTO_DIRS: [&str; 4] = ["src/bin", "tests", "examples", "benches"];
const AUTO_KINDS: [TargetKind; 4] = [
    TargetKind::Bin,
    TargetKind::Test,
    TargetKind::Example,
    TargetKind::Bench,
];
const AUTO_KEYS: [&str; 4] = ["autobins", "autotests", "autoexamples", "autobenches"];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    kind: TargetKind,
    name: Option<String>,
    path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edition {
    /// No `edition` key: 2015.
    Unset,
    Workspace,
    Legacy,
    Modern,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Manifest {
    package: Option<String>,
    /// The package's version, or `None` if it is the workspace's or not a plain string.
    version: Option<String>,
    workspace_version: Option<String>,
    /// The entries of the `[patch]` tables.
    patches: Vec<DepEntry>,
    edition: Edition,
    workspace_edition: Edition,
    is_workspace: bool,
    lib: Target,
    proc_macro: bool,
    targets: Vec<Target>,
    /// Whether cargo finds targets by itself in each of [`AUTO_DIRS`]: `autobins` and so on.
    auto: [bool; 4],
    deps: Vec<DepEntry>,
    workspace_deps: Vec<DepEntry>,
    /// The `[features]` table: each key with the values it lists.
    features: Vec<(String, Vec<String>)>,
    opaque: bool,
}

impl Manifest {
    fn parse(text: &str) -> Manifest {
        let mut m = Manifest {
            package: None,
            version: None,
            workspace_version: None,
            patches: Vec::new(),
            edition: Edition::Unset,
            workspace_edition: Edition::Unset,
            is_workspace: false,
            lib: Target {
                kind: TargetKind::Lib,
                name: None,
                path: None,
            },
            proc_macro: false,
            targets: Vec::new(),
            auto: [true; 4],
            deps: Vec::new(),
            workspace_deps: Vec::new(),
            features: Vec::new(),
            opaque: false,
        };
        let Some(entries) = toml::parse(text) else {
            m.opaque = true;
            return m;
        };
        for (table, key, value) in &entries {
            let table: Vec<&str> = table.iter().map(String::as_str).collect();
            let key: Vec<&str> = key.iter().map(String::as_str).collect();
            let edition = |v: &toml::Value| match v {
                toml::Value::Str(s) if s == "2015" => Edition::Legacy,
                toml::Value::Str(_) => Edition::Modern,
                _ => Edition::Workspace,
            };
            m.is_workspace |= table.first() == Some(&"workspace");
            match (table.as_slice(), key.as_slice()) {
                (["package"], ["name"]) => m.package = value.str(),
                (["package"], ["version"]) => m.version = value.str(),
                (["workspace", "package"], ["version"]) => m.workspace_version = value.str(),
                (["package"], ["edition"]) => m.edition = edition(value),
                (["package"], ["edition", "workspace"]) => m.edition = Edition::Workspace,
                // `package.workspace` points at another workspace root.
                (["package"], ["workspace"]) => m.opaque = true,
                (["workspace", "package"], ["edition"]) => m.workspace_edition = edition(value),
                (["package"], [key]) if AUTO_KEYS.contains(key) => {
                    let at = AUTO_KEYS.iter().position(|k| k == key).expect("contained");
                    m.auto[at] = !matches!(value, toml::Value::Bool(false));
                }
                (["features"], [name]) => {
                    let values = match value {
                        toml::Value::Array(v) => v.iter().filter_map(toml::Value::str).collect(),
                        _ => Vec::new(),
                    };
                    m.features.push((name.to_string(), values));
                }
                (["lib"], ["name"]) => m.lib.name = value.str(),
                (["lib"], ["path"]) => m.lib.path = value.str(),
                (["lib"], ["proc-macro" | "proc_macro"]) => {
                    m.proc_macro = matches!(value, toml::Value::Bool(true))
                }
                _ => m.absorb(&table, &key, value),
            }
        }
        m
    }

    /// The keys of `[features]`, and the optional normal dependencies that no feature names
    /// with `dep:`, which cargo makes features of their own, sorted.
    fn public_features(&self) -> Vec<String> {
        let named = |d: &DepEntry| {
            let dep = format!("dep:{}", d.key);
            self.features.iter().any(|(_, v)| v.contains(&dep))
        };
        let implicit = self
            .deps
            .iter()
            .filter(|d| d.optional && d.tables & NORMAL != 0);
        let mut out: Vec<String> = self.features.iter().map(|(k, _)| k.clone()).collect();
        out.extend(implicit.filter(|d| !named(d)).map(|d| d.key.clone()));
        out.sort();
        out.dedup();
        out
    }

    /// Takes an entry of a target array or a dependency table.
    fn absorb(&mut self, table: &[&str], key: &[&str], value: &toml::Value) {
        // `[target.'cfg(..)'.dependencies]` is a dependency table too.
        let table = match table {
            ["target", _, rest @ ..] => rest,
            t => t,
        };
        // The dependency list, and how many parts of the table path name it.
        let (deps, base) = match table {
            ["workspace", "dependencies", ..] => (&mut self.workspace_deps, 2),
            ["patch", _, ..] => (&mut self.patches, 2),
            [t, ..] if dep_table(t).is_some() => (&mut self.deps, 1),
            [t] if target_array(t).is_some() => {
                let kind = target_array(t).expect("checked");
                match (key, self.targets.last_mut()) {
                    // The header of an element.
                    ([], _) => self.targets.push(Target {
                        kind,
                        name: None,
                        path: None,
                    }),
                    (["path"], Some(t)) => t.path = value.str(),
                    (["name"], Some(t)) => t.name = value.str(),
                    _ => {}
                }
                return;
            }
            _ => return,
        };
        if key.is_empty() {
            return;
        }
        // `[dependencies.foo]` with `path = ".."`, or `foo = { path = ".." }`, or `foo.path`.
        let (name, field): (&str, &[&str]) = match (table.get(base), key) {
            (Some(name), field) => (name, field),
            (None, [name, field @ ..]) => (name, field),
            _ => return,
        };
        let i = match deps.iter().position(|d| d.key == name) {
            Some(i) => i,
            None => {
                deps.push(DepEntry {
                    key: name.to_string(),
                    ..DepEntry::default()
                });
                deps.len() - 1
            }
        };
        let dep = &mut deps[i];
        if let Some(t) = table.first().and_then(|t| dep_table(t)) {
            dep.tables |= t;
        }
        let mut set = |field: &[&str], value: &toml::Value| match field {
            // `foo = "1.2"` is the version requirement.
            [] | ["version"] => dep.version = value.str(),
            ["path"] => dep.path = value.str(),
            ["package"] => dep.package = value.str(),
            ["workspace"] => dep.workspace = matches!(value, toml::Value::Bool(true)),
            ["optional"] => dep.optional = matches!(value, toml::Value::Bool(true)),
            _ => {}
        };
        match value {
            toml::Value::Table(fields) if field.is_empty() => {
                for (k, v) in fields {
                    let k: Vec<&str> = k.iter().map(String::as_str).collect();
                    set(&k, v);
                }
            }
            v => set(field, v),
        }
    }
}

/// The bit of a dependency table.
fn dep_table(t: &str) -> Option<u8> {
    match t {
        "dependencies" => Some(NORMAL),
        "dev-dependencies" | "dev_dependencies" => Some(DEV),
        "build-dependencies" | "build_dependencies" => Some(BUILD),
        _ => None,
    }
}

fn target_array(t: &str) -> Option<TargetKind> {
    Some(match t {
        "bin" => TargetKind::Bin,
        "test" => TargetKind::Test,
        "example" => TargetKind::Example,
        "bench" => TargetKind::Bench,
        _ => return None,
    })
}

/// `dir` and a relative path, with `.` and `..` resolved. `None` if it leaves the tree.
pub fn resolve_path(dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

/// Whether a version meets a requirement, for a plain requirement such as `1`, `1.2` or
/// `^0.4.1`. `None` for any other requirement, and for a pre-release version.
fn req_matches(req: &str, version: &str) -> Option<bool> {
    let numbers = |s: &str| -> Option<Vec<u64>> { s.split('.').map(|p| p.parse().ok()).collect() };
    let req = numbers(req.strip_prefix('^').unwrap_or(req).trim())?;
    let v = numbers(version.split('+').next()?)?;
    if v.len() != 3 || req.is_empty() || req.len() > 3 {
        return None;
    }
    // The first part of the requirement that is not zero must be equal; the parts after it
    // are a lower bound.
    let fixed = req
        .iter()
        .position(|&n| n != 0)
        .map_or(req.len(), |i| i + 1);
    let same = req[..fixed] == v[..fixed];
    Some(same && v[fixed..req.len()] >= req[fixed..])
}

fn crate_name(name: &str) -> String {
    name.replace('-', "_")
}

/// The stem of the file `path` directly under `dir/`, or of `dir/<stem>/main.rs`.
fn target_stem<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(dir)?.strip_prefix('/')?;
    match rest.split_once('/') {
        None => rest.strip_suffix(".rs"),
        Some((stem, "main.rs")) => Some(stem),
        Some(_) => None,
    }
}

fn lay_out(manifests: &[(String, Manifest)], files: &[File]) -> Layout {
    let has = |path: &str| find(files, path).is_some();
    // The nearest manifest with a `[workspace]` table, at or above `dir`.
    let workspace = |dir: &str| {
        manifests
            .iter()
            .filter(|(d, m)| {
                m.is_workspace && (d.is_empty() || dir == d || dir.starts_with(&format!("{d}/")))
            })
            .max_by_key(|(d, _)| d.len())
            .map(|(d, m)| (d.as_str(), m))
    };
    let mut layout = Layout::default();
    // For each package, the range of its crates, the first being the library if it has one.
    let mut packages: Vec<(usize, std::ops::Range<usize>, bool)> = Vec::new();
    for (i, (dir, m)) in manifests.iter().enumerate() {
        let Some(package) = &m.package else { continue };
        let edition = match m.edition {
            Edition::Workspace => {
                workspace(dir).map_or(Edition::Unset, |(_, w)| w.workspace_edition)
            }
            e => e,
        };
        let legacy = !matches!(edition, Edition::Modern);
        let opaque = m.opaque || matches!(edition, Edition::Workspace);
        let first = layout.crates.len();
        let mut mine: Vec<Crate> = Vec::new();
        let at = layout.packages.len() as u32;
        let mut add = |name: &str, root: String, kind: TargetKind, target: &str| {
            if has(&root) && !mine.iter().any(|c| c.root == root) {
                mine.push(Crate {
                    name: crate_name(name),
                    root,
                    lib: kind == TargetKind::Lib,
                    package: at,
                    kind,
                    target: target.to_string(),
                    legacy,
                    opaque,
                });
            }
        };
        let lib_name = m.lib.name.as_deref().unwrap_or(package);
        let lib_path = m.lib.path.as_deref().unwrap_or("src/lib.rs");
        if let Some(root) = resolve_path(dir, lib_path) {
            add(lib_name, root, TargetKind::Lib, lib_name);
        }
        for t in &m.targets {
            if let Some(root) = t.path.as_deref().and_then(|p| resolve_path(dir, p)) {
                add(package, root, t.kind, t.name.as_deref().unwrap_or(package));
            }
        }
        add(package, join(dir, "src/main.rs"), TargetKind::Bin, package);
        add(package, join(dir, "build.rs"), TargetKind::Build, "build");
        let found = AUTO_DIRS.iter().zip(AUTO_KINDS).zip(m.auto);
        for ((auto, kind), _) in found.filter(|(_, on)| *on) {
            let auto = join(dir, auto);
            let from = files.partition_point(|f| f.path.as_str() < auto.as_str());
            for f in files[from..]
                .iter()
                .take_while(|f| f.path.starts_with(&auto))
            {
                if let Some(stem) = target_stem(&f.path, &auto) {
                    add(stem, f.path.clone(), kind, stem);
                }
            }
        }
        let has_lib = mine.first().is_some_and(|c| c.lib);
        layout.crates.extend(mine);
        layout.packages.push(Package {
            name: package.clone(),
            dir: dir.clone(),
            proc_macro: m.proc_macro,
            member: workspace(dir).map_or(dir.is_empty(), |(d, _)| d.is_empty()),
            version: m
                .version
                .clone()
                .or_else(|| workspace(dir).and_then(|(_, w)| w.workspace_version.clone())),
            features: m.public_features(),
        });
        packages.push((i, first..layout.crates.len(), has_lib));
    }
    // The library of the package whose manifest is in `dir`.
    let lib_of = |dir: &str| {
        packages
            .iter()
            .find(|(i, _, has_lib)| manifests[*i].0 == dir && *has_lib)
            .map(|(_, range, _)| range.start as u32)
    };
    // The version of the package whose manifest is in `dir`.
    let version_of = |dir: &str| {
        let (dir, m) = manifests
            .iter()
            .find(|(d, m)| d == dir && m.package.is_some())?;
        m.version
            .clone()
            .or_else(|| workspace(dir).and_then(|(_, w)| w.workspace_version.clone()))
    };
    for (i, range, has_lib) in &packages {
        let (dir, m) = &manifests[*i];
        let ws = workspace(dir);
        let mut rows: Vec<(String, DepTarget, u8)> = Vec::new();
        for d in &m.deps {
            // A `workspace = true` entry takes its source from the workspace's table.
            let (from, source) = match (d.workspace, ws) {
                (false, _) => (dir.as_str(), Some(d)),
                (true, Some((wdir, w))) => (wdir, w.workspace_deps.iter().find(|e| e.key == d.key)),
                (true, None) => (dir.as_str(), None),
            };
            let Some(source) = source else {
                rows.push((crate_name(&d.key), DepTarget::Unknown, d.tables));
                continue;
            };
            let at = |from: &str, p: &str| {
                resolve_path(from, p)
                    .and_then(|dir| lib_of(&dir))
                    .map_or(DepTarget::Unknown, DepTarget::Crate)
            };
            // A registry dependency may be patched to a path at the workspace root.
            let package = source.package.as_deref().or(d.package.as_deref());
            let package = package.unwrap_or(&d.key);
            let (root, patches) = match ws {
                Some((wdir, w)) => (wdir, &w.patches),
                None => (dir.as_str(), &m.patches),
            };
            let patch = patches
                .iter()
                .find(|p| p.package.as_deref().unwrap_or(&p.key) == package);
            let target = match (&source.path, patch.and_then(|p| p.path.as_deref())) {
                (Some(p), _) => at(from, p),
                (None, Some(p)) => {
                    let version = resolve_path(root, p).and_then(|dir| version_of(&dir));
                    match (source.version.as_deref(), version) {
                        (Some(req), Some(v)) => match req_matches(req, &v) {
                            Some(true) => at(root, p),
                            Some(false) => DepTarget::External,
                            None => DepTarget::Unknown,
                        },
                        (Some(_), None) => DepTarget::Unknown,
                        // No requirement: a git dependency, which a registry patch leaves.
                        (None, _) => DepTarget::External,
                    }
                }
                (None, None) => DepTarget::External,
            };
            // A renamed dependency goes by its key; another by the name of its library.
            let renamed = d.package.is_some() || source.package.is_some();
            let name = match target {
                DepTarget::Crate(c) if !renamed => layout.crates[c as usize].name.clone(),
                _ => crate_name(&d.key),
            };
            rows.push((name, target, d.tables));
        }
        for c in range.clone() {
            // Every other target of a package depends on its library.
            if *has_lib && c != range.start {
                let lib = &layout.crates[range.start];
                layout.deps.push(Dep {
                    krate: c as u32,
                    name: lib.name.clone(),
                    target: DepTarget::Crate(range.start as u32),
                    tables: NORMAL,
                });
            }
            for (name, target, tables) in &rows {
                layout.deps.push(Dep {
                    krate: c as u32,
                    name: name.clone(),
                    target: *target,
                    tables: *tables,
                });
            }
        }
    }
    // One row per name. Two entries that disagree, as a dependency and a dev-dependency of
    // one name with different sources, leave the name unknown.
    layout
        .deps
        .sort_by(|a, b| (a.krate, &a.name).cmp(&(b.krate, &b.name)));
    layout.deps.dedup_by(|b, a| {
        let same = a.krate == b.krate && a.name == b.name;
        if same && a.target != b.target {
            a.target = DepTarget::Unknown;
        }
        if same {
            a.tables |= b.tables;
        }
        same
    });
    layout
}

/// A reader for the TOML that manifests use. It gives up on anything else.
mod toml {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Value {
        Str(String),
        Bool(bool),
        /// An inline table: each key path with its value.
        Table(Vec<(Vec<String>, Value)>),
        Array(Vec<Value>),
        /// A number or a date.
        Other,
    }

    impl Value {
        pub fn str(&self) -> Option<String> {
            match self {
                Value::Str(s) => Some(s.clone()),
                _ => None,
            }
        }
    }

    /// One `key = value` line: the table it is in, its key path and its value.
    pub type Entry = (Vec<String>, Vec<String>, Value);

    /// The entries of a document, in order, or `None` if the reader does not know its syntax.
    pub fn parse(text: &str) -> Option<Vec<Entry>> {
        let mut p = Parser { rest: text };
        let mut table = Vec::new();
        let mut out = Vec::new();
        loop {
            p.skip(true);
            if p.rest.is_empty() {
                return Some(out);
            }
            if p.eat("[") {
                let array = p.eat("[");
                table = p.key()?;
                if !p.eat("]") || (array && !p.eat("]")) {
                    return None;
                }
                // A header is an entry with no key: an empty `[workspace]` still makes a
                // workspace, and the header of an array element starts an element.
                out.push((table.clone(), Vec::new(), Value::Other));
            } else {
                let key = p.key()?;
                if !p.eat("=") {
                    return None;
                }
                out.push((table.clone(), key, p.value()?));
            }
            // Only a comment may follow on the line.
            p.skip(false);
            if !(p.rest.is_empty() || p.rest.starts_with('\n') || p.rest.starts_with("\r\n")) {
                return None;
            }
        }
    }

    struct Parser<'a> {
        rest: &'a str,
    }

    impl Parser<'_> {
        /// Skips blanks and comments, and with `lines`, line ends.
        fn skip(&mut self, lines: bool) {
            loop {
                let blank = |c: char| c == ' ' || c == '\t' || (lines && (c == '\n' || c == '\r'));
                self.rest = self.rest.trim_start_matches(blank);
                match self.rest.strip_prefix('#') {
                    Some(comment) => {
                        self.rest = &comment[comment.find('\n').unwrap_or(comment.len())..]
                    }
                    None => return,
                }
            }
        }

        fn eat(&mut self, token: &str) -> bool {
            self.skip(false);
            match self.rest.strip_prefix(token) {
                Some(rest) => {
                    self.rest = rest;
                    true
                }
                None => false,
            }
        }

        /// A dotted key.
        fn key(&mut self) -> Option<Vec<String>> {
            let mut parts = Vec::new();
            loop {
                self.skip(false);
                if self.rest.starts_with(['"', '\'']) {
                    parts.push(self.string()?);
                } else {
                    let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
                    let n = self.rest.find(|c| !bare(c)).unwrap_or(self.rest.len());
                    if n == 0 {
                        return None;
                    }
                    parts.push(self.rest[..n].to_string());
                    self.rest = &self.rest[n..];
                }
                if !self.eat(".") {
                    return Some(parts);
                }
            }
        }

        /// A single-line string. A multi-line string is not read.
        fn string(&mut self) -> Option<String> {
            let quote = self.rest.chars().next()?;
            if self.rest.starts_with("\"\"\"") || self.rest.starts_with("'''") {
                return None;
            }
            let body = &self.rest[1..];
            let mut out = String::new();
            let mut chars = body.char_indices();
            while let Some((i, c)) = chars.next() {
                match c {
                    c if c == quote => {
                        self.rest = &body[i + 1..];
                        return Some(out);
                    }
                    '\n' => return None,
                    '\\' if quote == '"' => match chars.next()?.1 {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        // Other escapes do not occur in the names and paths that are read.
                        _ => return None,
                    },
                    c => out.push(c),
                }
            }
            None
        }

        fn value(&mut self) -> Option<Value> {
            self.skip(false);
            match self.rest.chars().next()? {
                // A multi-line string: no key that is read holds one.
                '"' | '\'' if self.rest.starts_with("\"\"\"") || self.rest.starts_with("'''") => {
                    let quote = &self.rest[..3];
                    let end = self.rest[3..].find(quote)?;
                    self.rest = self.rest[end + 6..].trim_start_matches(['"', '\'']);
                    Some(Value::Other)
                }
                '"' | '\'' => self.string().map(Value::Str),
                '{' => {
                    self.eat("{");
                    let mut fields = Vec::new();
                    // TOML 1.1 allows line ends and a trailing comma in an inline table.
                    loop {
                        self.skip(true);
                        if self.eat("}") {
                            return Some(Value::Table(fields));
                        }
                        let key = self.key()?;
                        if !self.eat("=") {
                            return None;
                        }
                        fields.push((key, self.value()?));
                        self.skip(true);
                        if !self.eat(",") && !self.rest.starts_with('}') {
                            return None;
                        }
                    }
                }
                '[' => {
                    self.eat("[");
                    let mut items = Vec::new();
                    loop {
                        self.skip(true);
                        if self.eat("]") {
                            return Some(Value::Array(items));
                        }
                        items.push(self.value()?);
                        self.skip(true);
                        if !self.eat(",") && !self.rest.starts_with(']') {
                            return None;
                        }
                    }
                }
                _ => {
                    let end = |c: char| matches!(c, ',' | ']' | '}' | '#' | '\n' | '\r');
                    let n = self.rest.find(end).unwrap_or(self.rest.len());
                    let word = self.rest[..n].trim_end();
                    self.rest = &self.rest[word.len()..];
                    match word {
                        "" => None,
                        "true" => Some(Value::Bool(true)),
                        "false" => Some(Value::Bool(false)),
                        _ => Some(Value::Other),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(manifests: &[(&str, &str)], rs: &[&str]) -> Layout {
        let mut files: Vec<File> = rs
            .iter()
            .map(|p| File {
                path: p.to_string(),
                blob: String::new(),
            })
            .collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let manifests: Vec<(String, Manifest)> = manifests
            .iter()
            .map(|(dir, text)| (dir.to_string(), Manifest::parse(text)))
            .collect();
        lay_out(&manifests, &files)
    }

    #[test]
    fn targets_and_path_dependencies() {
        let l = layout(
            &[
                (
                    "",
                    "[workspace]\nmembers = [\n  \"a\", # one\n  \"b\",\n]\n\
                     [workspace.package]\nedition = \"2021\"\n\
                     [workspace.dependencies]\nb-lib = { path = \"b\" }\nserde = \"1\"\n",
                ),
                (
                    "a",
                    "[package]\nname = \"a\"\nedition.workspace = true\n\
                     [dependencies]\nb-lib.workspace = true\nserde = { workspace = true }\n\
                     renamed = { path = \"../b\", package = \"b-lib\" }\n\
                     [target.'cfg(unix)'.dev-dependencies.gone]\npath = \"../gone\"\n",
                ),
                (
                    "b",
                    "[package]\nname = \"b-lib\"\nedition = \"2021\"\n[lib]\nname = \"bee\"\n\
                     path = \"lib.rs\"\n[[bin]]\nname = \"tool\"\npath = \"tool/main.rs\"\n",
                ),
            ],
            &[
                "a/src/lib.rs",
                "a/src/main.rs",
                "a/src/bin/x.rs",
                "a/tests/t.rs",
                "a/tests/dir/main.rs",
                "a/tests/dir/helper.rs",
                "a/build.rs",
                "b/lib.rs",
                "b/tool/main.rs",
            ],
        );
        let roots: Vec<(&str, &str)> = l
            .crates
            .iter()
            .map(|c| (c.name.as_str(), c.root.as_str()))
            .collect();
        assert_eq!(
            roots,
            [
                ("a", "a/src/lib.rs"),
                ("a", "a/src/main.rs"),
                ("a", "a/build.rs"),
                ("x", "a/src/bin/x.rs"),
                ("dir", "a/tests/dir/main.rs"),
                ("t", "a/tests/t.rs"),
                ("bee", "b/lib.rs"),
                ("b_lib", "b/tool/main.rs"),
            ]
        );
        assert!(l.crates.iter().all(|c| !c.legacy && !c.opaque));
        // The library of `a`: `bee` by its library name, `renamed` by its key.
        assert_eq!(l.dep(0, "bee"), Some(DepTarget::Crate(6)));
        assert_eq!(l.dep(0, "renamed"), Some(DepTarget::Crate(6)));
        assert_eq!(l.dep(0, "serde"), Some(DepTarget::External));
        assert_eq!(l.dep(0, "gone"), Some(DepTarget::Unknown));
        assert_eq!(l.dep(0, "b_lib"), None);
        assert_eq!(l.dep(0, "a"), None);
        // A binary and a test depend on their package's library.
        assert_eq!(l.dep(1, "a"), Some(DepTarget::Crate(0)));
        assert_eq!(l.dep(5, "a"), Some(DepTarget::Crate(0)));
        assert_eq!(l.dep(7, "bee"), Some(DepTarget::Crate(6)));
    }

    #[test]
    fn a_package_that_turns_off_target_discovery() {
        let l = layout(
            &[(
                "",
                "[package]\nname = \"p\"\nedition = \"2021\"\nautotests = false\n\
                 autobins = false\n[[test]]\nname = \"integration\"\npath = \"tests/tests.rs\"\n",
            )],
            &[
                "src/lib.rs",
                "src/bin/tool.rs",
                "tests/tests.rs",
                "tests/feature.rs",
                "examples/e.rs",
            ],
        );
        let roots: Vec<&str> = l.crates.iter().map(|c| c.root.as_str()).collect();
        // `tests/feature.rs` is a module of `tests/tests.rs`, not a test of its own.
        assert_eq!(roots, ["src/lib.rs", "tests/tests.rs", "examples/e.rs"]);
    }

    #[test]
    fn edition_2015_and_unread_manifests() {
        let l = layout(
            &[
                ("old", "[package]\nname = \"old\"\n"),
                (
                    "odd",
                    "[package]\nname = \"odd\"\nedition = \"2021\"\ndescription = \"\"\"\nx\"\"\"\n\
                     [dependencies]\nold = { path = \"../old\" }\n",
                ),
                (
                    "bad",
                    "[package]\nname = \"bad\"\nedition = \"2021\"\nx = \"\\u0041\"\n",
                ),
            ],
            &["old/src/lib.rs", "odd/src/lib.rs", "bad/src/lib.rs"],
        );
        let named = |name: &str| l.crates.iter().position(|c| c.name == name);
        let old = named("old").expect("old");
        assert!(l.crates[old].legacy && !l.crates[old].opaque);
        // A multi-line string is skipped.
        let odd = named("odd").expect("odd") as u32;
        assert_eq!(l.dep(odd, "old"), Some(DepTarget::Crate(old as u32)));
        // An escape that the reader does not know stops it: no crate comes from that manifest.
        assert_eq!(named("bad"), None);
    }

    #[test]
    fn patched_registry_dependencies() {
        let l = layout(
            &[
                (
                    "",
                    "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n\
                     [patch.crates-io]\nb = { path = \"b\" }\nc = { path = \"c\" }\n",
                ),
                (
                    "a",
                    "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                     [dependencies]\nb = \"1.2\"\nc = { version = \"0.3\" }\n\
                     [dev-dependencies]\nother = \"1\"\n",
                ),
                (
                    "b",
                    "[package]\nname = \"b\"\nversion = \"1.4.0\"\nedition = \"2021\"\n",
                ),
                (
                    "c",
                    "[package]\nname = \"c\"\nversion = \"0.4.0\"\nedition = \"2021\"\n",
                ),
            ],
            &["a/src/lib.rs", "b/src/lib.rs", "c/src/lib.rs"],
        );
        assert_eq!(l.dep(0, "b"), Some(DepTarget::Crate(1)));
        // 0.4.0 does not meet `0.3`: the patch is unused, and the registry's crate is.
        assert_eq!(l.dep(0, "c"), Some(DepTarget::External));
        assert_eq!(l.dep(0, "other"), Some(DepTarget::External));
    }

    #[test]
    fn version_requirements() {
        assert_eq!(req_matches("1", "1.54.2"), Some(true));
        assert_eq!(req_matches("1.55", "1.54.2"), Some(false));
        assert_eq!(req_matches("^1.4.1", "1.4.3"), Some(true));
        assert_eq!(req_matches("2", "1.4.3"), Some(false));
        assert_eq!(req_matches("0.4", "0.4.6"), Some(true));
        assert_eq!(req_matches("0.4.7", "0.4.6"), Some(false));
        assert_eq!(req_matches("0.3", "0.4.6"), Some(false));
        assert_eq!(req_matches("0", "0.4.6"), Some(true));
        assert_eq!(req_matches("0.0.3", "0.0.4"), Some(false));
        assert_eq!(req_matches(">=1", "1.0.0"), None);
        assert_eq!(req_matches("1", "1.0.0-rc.1"), None);
    }

    #[test]
    fn paths_resolve() {
        assert_eq!(
            resolve_path("a/b", "../c/./d.rs").as_deref(),
            Some("a/c/d.rs")
        );
        assert_eq!(resolve_path("", "x").as_deref(), Some("x"));
        assert_eq!(resolve_path("a", "../../x"), None);
    }
}
