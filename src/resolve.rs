//! Query-time name resolution over the facts of one revision. A path at a site resolves to a
//! definition through the module tree, `use`, `pub use`, globs, `self`, `super`, `crate` and
//! the crates of the repository, or the answer is [`Outcome::Unknown`] with a reason. There is
//! no guess by name.
//!
//! The world is built in three states, each a type: [`Loaded`] (files, facts, crates),
//! [`Laid`] (module tree) and [`World`] (impl index). A path walk is a state machine too: a
//! [`Step`] is where the walk stands after a segment, and [`Resolver::member`] takes a step
//! and a segment to the next step. Every table is a sorted `Vec`; a lookup is a binary search.

use std::io;

use crate::{
    facts::{
        ABSOLUTE, CTOR, DYN, Def, Facts, HEAD_BOUND, METHOD, NONE, OPAQUE, OwnerKind, PathRef,
        Recv, Seg, Site, SiteKind, Use, Vis,
    },
    layout::{self, DepTarget, File, Layout, resolve_path},
    outline::Kind,
    source::ObjectSource,
    symtree::{Index, join},
};

/// A definition: a row of a file's `defs` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DefId {
    pub file: u32,
    pub def: u32,
}

const NO_DEF: DefId = DefId {
    file: NONE,
    def: NONE,
};

/// Why a site has no exact answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    /// The path has a part that is not a name, such as `<T as Trait>::`.
    Opaque,
    /// The path starts at a generic parameter or a local binding.
    Bound,
    /// Two definitions or imports of the name, as under two `#[cfg]`s.
    Ambiguous,
    /// A macro call in scope may declare the name.
    Macro,
    /// The call is in the arguments of a macro that may use them in any way.
    MacroArgs,
    /// A glob import whose module is unknown may bind the name.
    Glob,
    /// A glob import of an external crate may shadow the name.
    ExternalGlob,
    /// The module has no such name: it is generated, or disabled by a `cfg`.
    NotFound,
    /// The file of a `mod` declaration was not found, or two files match.
    ModuleFile,
    /// An associated item that no inherent impl has: a trait's, or a derived one.
    TraitItem,
    /// A type alias whose target is not a plain path.
    Alias,
    /// `Self` where the self type is not a plain path.
    SelfType,
    /// A path dependency whose crate was not found.
    Dependency,
    /// The crate's manifest could not be read.
    Manifest,
    /// An edition 2015 crate.
    Edition2015,
    /// The file is in no crate's module tree.
    NoCrate,
    /// A method call whose receiver has no declared type that names a definition here.
    Method,
    /// `pub(in path)` on a name that a glob may import.
    Visibility,
    /// The file is in several crates, and the site resolves differently in them.
    Split,
    /// Imports that nest too deeply.
    Depth,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Opaque => "qualified path",
            Reason::Bound => "generic parameter or local",
            Reason::Ambiguous => "several definitions",
            Reason::Macro => "macro in scope",
            Reason::MacroArgs => "macro arguments",
            Reason::Glob => "unknown glob import",
            Reason::ExternalGlob => "external glob import",
            Reason::NotFound => "name not found",
            Reason::ModuleFile => "module file not found",
            Reason::TraitItem => "trait or derived item",
            Reason::Alias => "type alias",
            Reason::SelfType => "self type",
            Reason::Dependency => "dependency not found",
            Reason::Manifest => "manifest not read",
            Reason::Edition2015 => "edition 2015",
            Reason::NoCrate => "file in no crate",
            Reason::Method => "method call",
            Reason::Visibility => "restricted visibility",
            Reason::Split => "differs between crates",
            Reason::Depth => "imports nest too deeply",
        }
    }
}

/// The answer for one segment of a site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Exactly this definition.
    Resolved(DefId),
    /// A call through a trait object: the trait's method. [`World::dispatch`] lists the impls.
    Dispatch(DefId),
    /// The root module of a crate of the repository.
    Root(u32),
    /// A name of another crate, the standard library or the language.
    External,
    Unknown(Reason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ns {
    Type,
    Value,
}

/// Where a path walk stands after a segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Module(u32),
    /// A definition, and the module that it was found in.
    Def(DefId, u32),
    /// A function of a trait, named through the trait: which impl runs is not in the path.
    TraitFn(DefId),
    External,
    Unknown(Reason),
}

/// The result of a lookup in one scope.
enum Found {
    Is(Step),
    /// Not bound here. With `shadow`, an external glob import here may bind it.
    Not {
        shadow: bool,
    },
}

/// A module of a crate: a file, or an inline module of one.
#[derive(Clone, Debug)]
pub struct Module {
    pub krate: u32,
    pub file: u32,
    pub scope: u32,
    pub parent: u32,
    /// The `mod` item. [`NO_DEF`] for a crate root.
    pub decl: DefId,
    /// Where the files of its `mod` declarations are, if that is known.
    dir: Option<String>,
}

/// An impl whose self type is a definition of the repository. `impls` is sorted by `ty`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImplRow {
    ty: DefId,
    /// The trait of a trait impl, if it is a definition of the repository.
    trait_: DefId,
    has_trait: bool,
    file: u32,
    owner: u32,
    module: u32,
}

/// The `.rs` files of a revision with their facts, and the crates.
pub struct Loaded {
    pub files: Vec<File>,
    /// The facts of each distinct blob, and for each file, the index of its blob's.
    by_blob: Vec<Facts>,
    blob_of: Vec<u32>,
    pub layout: Layout,
}

impl Loaded {
    /// Reads the tree, the manifests and the facts of every `.rs` file. Facts that are not in
    /// the store are parsed and stored.
    pub fn read<S: ObjectSource>(ix: &mut Index<S>, tree: &str) -> io::Result<Loaded> {
        ix.add_root(tree);
        let all = layout::files(&mut ix.source, tree)?;
        let layout = Layout::read(&mut ix.source, &all)?;
        let files: Vec<File> = all
            .into_iter()
            .filter(|f| f.path.ends_with(".rs"))
            .collect();
        let mut blobs: Vec<String> = files.iter().map(|f| f.blob.clone()).collect();
        blobs.sort_unstable();
        blobs.dedup();
        let by_blob = ix.facts(&blobs)?;
        let blob_of = files
            .iter()
            .map(|f| blobs.binary_search(&f.blob).expect("listed") as u32)
            .collect();
        Ok(Loaded {
            files,
            by_blob,
            blob_of,
            layout,
        })
    }

    pub fn facts(&self, file: u32) -> &Facts {
        &self.by_blob[self.blob_of[file as usize] as usize]
    }

    /// Builds the module tree of every crate from the `mod` declarations.
    pub fn lay(self) -> Laid {
        let mut laid = Laid {
            modules: Vec::new(),
            children: Vec::new(),
            by_place: Vec::new(),
            roots: vec![NONE; self.layout.crates.len()],
            loaded: self,
        };
        // The crate that last took each file, so that a file is in a crate once, and the
        // module that it got there.
        let mut taken = vec![NONE; laid.loaded.files.len()];
        let mut home = vec![NONE; laid.loaded.files.len()];
        for krate in 0..laid.loaded.layout.crates.len() as u32 {
            let root = &laid.loaded.layout.crates[krate as usize].root;
            let Some(file) = layout::find(&laid.loaded.files, root) else {
                continue;
            };
            let dir = root.rsplit_once('/').map_or("", |(d, _)| d).to_string();
            laid.roots[krate as usize] = laid.modules.len() as u32;
            let mut todo = vec![(file as u32, NONE, NO_DEF, Some(dir))];
            while let Some((file, parent, decl, dir)) = todo.pop() {
                if std::mem::replace(&mut taken[file as usize], krate) == krate {
                    // A second declaration of the same module, under another `cfg`.
                    let module = home[file as usize];
                    if laid.modules[module as usize].parent == parent && parent != NONE {
                        laid.children.push((parent, decl, module));
                    }
                    continue;
                }
                home[file as usize] = laid.modules.len() as u32;
                laid.add_file(krate, file, parent, decl, dir, &mut todo);
            }
        }
        laid.children.sort_unstable();
        laid.by_place = (0..laid.modules.len() as u32).collect();
        laid.by_place.sort_unstable_by_key(|&m| {
            let m = &laid.modules[m as usize];
            (m.file, m.scope, m.krate)
        });
        laid
    }
}

/// [`Loaded`], with the module tree of every crate.
pub struct Laid {
    pub loaded: Loaded,
    pub modules: Vec<Module>,
    /// `(parent module, the mod item's def, child module)`, sorted.
    children: Vec<(u32, DefId, u32)>,
    /// Module indices, sorted by `(file, scope, crate)`.
    by_place: Vec<u32>,
    /// The root module of each crate, or [`NONE`] if its root file is missing.
    pub roots: Vec<u32>,
}

type Todo = Vec<(u32, u32, DefId, Option<String>)>;

impl Laid {
    /// Adds the modules of one file of a crate, and queues the files of its `mod`
    /// declarations.
    fn add_file(
        &mut self,
        krate: u32,
        file: u32,
        parent: u32,
        decl: DefId,
        dir: Option<String>,
        todo: &mut Todo,
    ) {
        let facts = self.loaded.facts(file);
        let path = &self.loaded.files[file as usize].path;
        let file_dir = path.rsplit_once('/').map_or("", |(d, _)| d);
        // The module of each module scope of the file.
        let mut module = vec![NONE; facts.scopes.len()];
        module[0] = self.modules.len() as u32;
        self.modules.push(Module {
            krate,
            file,
            scope: 0,
            parent,
            decl,
            dir,
        });
        if parent != NONE {
            self.children.push((parent, decl, module[0]));
        }
        // Inline modules, in scope order: a parent scope comes before its children.
        let mut inline: Vec<(u32, u32)> = facts
            .defs
            .iter()
            .enumerate()
            .filter(|(_, d)| d.kind == Kind::Mod && d.link != NONE)
            .map(|(i, d)| (d.link, i as u32))
            .collect();
        inline.sort_unstable();
        for (scope, def) in inline {
            let d = &facts.defs[def as usize];
            let parent = module[facts.module_of(d.scope) as usize];
            let dir = match (
                &self.modules[parent as usize].dir,
                facts.scopes[scope as usize],
            ) {
                (Some(dir), s) if !s.path_attr => Some(join(dir, facts.name(d.name))),
                _ => None,
            };
            module[scope as usize] = self.modules.len() as u32;
            let decl = DefId { file, def };
            self.children.push((parent, decl, module[scope as usize]));
            self.modules.push(Module {
                krate,
                file,
                scope,
                parent,
                decl,
                dir,
            });
        }
        for m in &facts.mods {
            let d = &facts.defs[m.def as usize];
            let scope = facts.module_of(d.scope);
            let parent = module[scope as usize];
            let Some(dir) = &self.modules[parent as usize].dir else {
                continue;
            };
            let name = facts.name(d.name);
            let found = match (m.opaque, m.path) {
                (true, _) => continue,
                (false, NONE) => {
                    let flat = join(dir, &format!("{name}.rs"));
                    let nested = join(dir, &format!("{name}/mod.rs"));
                    let files = &self.loaded.files;
                    match (layout::find(files, &flat), layout::find(files, &nested)) {
                        (Some(f), None) | (None, Some(f)) => Some((f, Some(join(dir, name)))),
                        _ => None,
                    }
                }
                (false, attr) => {
                    // At the top of a file the path is relative to the file's directory;
                    // inside an inline module, to the module's.
                    let base = if scope == 0 { file_dir } else { dir.as_str() };
                    resolve_path(base, facts.name(attr)).and_then(|p| {
                        let dir = p.rsplit_once('/').map_or("", |(d, _)| d).to_string();
                        layout::find(&self.loaded.files, &p).map(|f| (f, Some(dir)))
                    })
                }
            };
            if let Some((f, dir)) = found {
                let decl = DefId { file, def: m.def };
                todo.push((f as u32, parent, decl, dir));
            }
        }
    }

    /// Resolves every impl header and indexes the impls by self type and by trait.
    pub fn index(self) -> World {
        let mut impls = Vec::new();
        let r = Resolver {
            laid: &self,
            impls: &[],
            trait_names: &[],
        };
        // The names of the items of every trait and trait impl.
        let mut trait_names: Vec<String> = Vec::new();
        for facts in &self.loaded.by_blob {
            let of_trait = |d: &&Def| {
                facts.owners.get(d.owner as usize).is_some_and(|o| {
                    o.kind == OwnerKind::Trait || (o.kind == OwnerKind::Impl && o.has_trait)
                })
            };
            trait_names.extend(
                facts
                    .defs
                    .iter()
                    .filter(of_trait)
                    .map(|d| facts.name(d.name).to_string()),
            );
        }
        trait_names.sort_unstable();
        trait_names.dedup();
        for (m, module) in self.modules.iter().enumerate() {
            let facts = self.loaded.facts(module.file);
            for (o, owner) in facts.owners.iter().enumerate() {
                if owner.kind != OwnerKind::Impl || facts.module_of(owner.scope) != module.scope {
                    continue;
                }
                let place = Place {
                    module: m as u32,
                    scope: owner.scope,
                };
                let header = |path: PathRef| match r.type_of(place, NONE, path) {
                    Step::Def(id, _) => id,
                    _ => NO_DEF,
                };
                let ty = header(owner.self_path);
                if ty != NO_DEF {
                    impls.push(ImplRow {
                        ty,
                        trait_: header(owner.trait_path),
                        has_trait: owner.has_trait,
                        file: module.file,
                        owner: o as u32,
                        module: m as u32,
                    });
                }
            }
        }
        impls.sort_unstable_by_key(|i| (i.ty, i.file, i.owner, i.module));
        impls.dedup_by_key(|i| (i.ty, i.file, i.owner));
        let mut by_trait: Vec<u32> = (0..impls.len() as u32)
            .filter(|&i| impls[i as usize].trait_ != NO_DEF)
            .collect();
        by_trait.sort_unstable_by_key(|&i| impls[i as usize].trait_);
        let mut by_decl: Vec<u32> = (0..self.modules.len() as u32).collect();
        by_decl.sort_unstable_by_key(|&m| self.modules[m as usize].decl);
        World {
            laid: self,
            impls,
            by_trait,
            by_decl,
            trait_names,
        }
    }
}

/// [`Laid`], with the impls of every type: the state that answers queries.
pub struct World {
    pub laid: Laid,
    impls: Vec<ImplRow>,
    /// Indices of the impls of repository traits, sorted by trait.
    by_trait: Vec<u32>,
    /// Module indices, sorted by their `mod` item.
    by_decl: Vec<u32>,
    /// The names of the items of every trait and trait impl, sorted.
    trait_names: Vec<String>,
}

impl World {
    pub fn build<S: ObjectSource>(ix: &mut Index<S>, tree: &str) -> io::Result<World> {
        Ok(Loaded::read(ix, tree)?.lay().index())
    }

    pub fn files(&self) -> &[File] {
        &self.laid.loaded.files
    }

    pub fn facts(&self, file: u32) -> &Facts {
        self.laid.loaded.facts(file)
    }

    pub fn def(&self, id: DefId) -> &Def {
        &self.facts(id.file).defs[id.def as usize]
    }

    /// The file of the module that a `mod name;` item declares, if it was found.
    pub fn module_file(&self, decl: DefId) -> Option<u32> {
        let modules = &self.laid.modules;
        let at = self
            .by_decl
            .partition_point(|&m| modules[m as usize].decl < decl);
        let m = &modules[*self.by_decl.get(at)? as usize];
        (m.decl == decl && m.scope == 0).then_some(m.file)
    }

    fn resolver(&self) -> Resolver<'_> {
        Resolver {
            laid: &self.laid,
            impls: &self.impls,
            trait_names: &self.trait_names,
        }
    }

    /// The outcome of each segment of a `use` leaf's path in the type namespace, or with
    /// `value`, in the value namespace.
    pub fn use_leaf(&self, file: u32, u: &Use, value: bool, out: &mut Vec<Outcome>) {
        let at = At {
            scope: u.scope,
            within: NONE,
            kind: if value {
                SiteKind::Value
            } else {
                SiteKind::Type
            },
            path: u.path,
            import: true,
            tokens: false,
            method: None,
        };
        self.outcomes(file, &at, out)
    }

    /// The outcome of each segment of a site's path, in `out`.
    pub fn site(&self, file: u32, site: &Site, out: &mut Vec<Outcome>) {
        let at = At {
            scope: site.scope,
            within: site.within,
            kind: site.kind,
            path: site.path,
            import: false,
            tokens: site.recv == Recv::Tokens,
            method: (site.kind == SiteKind::Method).then_some(site),
        };
        self.outcomes(file, &at, out)
    }

    /// A file that is in several crates gives a segment's outcome only where every crate
    /// agrees.
    fn outcomes(&self, file: u32, site: &At, out: &mut Vec<Outcome>) {
        out.clear();
        let facts = self.facts(file);
        let scope = facts.module_of(site.scope);
        let laid = &self.laid;
        let from = laid.by_place.partition_point(|&m| {
            let m = &laid.modules[m as usize];
            (m.file, m.scope) < (file, scope)
        });
        let mut first = true;
        let mut one = Vec::new();
        for &m in &laid.by_place[from..] {
            let module = &laid.modules[m as usize];
            if (module.file, module.scope) != (file, scope) {
                break;
            }
            let place = Place {
                module: m,
                scope: site.scope,
            };
            one.clear();
            if laid.loaded.layout.crates[module.krate as usize].legacy {
                one.resize(
                    site.path.len as usize,
                    Outcome::Unknown(Reason::Edition2015),
                );
            } else {
                self.resolver().site(file, place, site, &mut one);
            }
            if first {
                std::mem::swap(out, &mut one);
            }
            for (a, b) in out.iter_mut().zip(&one) {
                if !first && a != b {
                    *a = Outcome::Unknown(Reason::Split);
                }
            }
            first = false;
        }
        if first {
            out.resize(site.path.len as usize, Outcome::Unknown(Reason::NoCrate));
        }
    }

    /// The impls' methods that a [`Outcome::Dispatch`] call of the trait method `method` can
    /// run: the method of that name in each impl of the trait in the repository.
    pub fn dispatch(&self, method: DefId) -> Vec<DefId> {
        let def = self.def(method);
        let facts = self.facts(method.file);
        let trait_ = DefId {
            file: method.file,
            def: facts.owners[def.owner as usize].def,
        };
        let from = self
            .by_trait
            .partition_point(|&i| self.impls[i as usize].trait_ < trait_);
        let mut out = Vec::new();
        for &i in &self.by_trait[from..] {
            let row = &self.impls[i as usize];
            if row.trait_ != trait_ {
                break;
            }
            let f = self.facts(row.file);
            let Some(sym) = f.sym(facts.name(def.name)) else {
                continue;
            };
            let found = f.defs_named(row.owner, f.owners[row.owner as usize].scope, sym);
            let first = f.def_index(found);
            out.extend((0..found.len() as u32).map(|k| DefId {
                file: row.file,
                def: first + k,
            }));
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether a definition is a function that a trait declares.
    pub fn is_trait_fn(&self, id: DefId) -> bool {
        let facts = self.facts(id.file);
        let def = &facts.defs[id.def as usize];
        def.kind == Kind::Fn
            && facts
                .owners
                .get(def.owner as usize)
                .is_some_and(|o| o.kind == OwnerKind::Trait)
    }

    /// The name of the trait, for an item of a trait impl.
    pub fn impl_trait(&self, id: DefId) -> Option<&str> {
        let facts = self.facts(id.file);
        let owner = facts
            .owners
            .get(facts.defs[id.def as usize].owner as usize)?;
        let last = facts.segs(owner.trait_path).last()?;
        Some(facts.name(last.name))
    }

    /// The path of a definition from its crate: `krate::module::Type::name`.
    pub fn path_of(&self, id: DefId) -> String {
        let facts = self.facts(id.file);
        let def = &facts.defs[id.def as usize];
        let laid = &self.laid;
        let scope = facts.module_of(def.scope);
        let at = laid.by_place.partition_point(|&m| {
            let m = &laid.modules[m as usize];
            (m.file, m.scope) < (id.file, scope)
        });
        let mut parts = vec![facts.name(def.name).to_string()];
        if def.owner != NONE {
            let owner = &facts.owners[def.owner as usize];
            parts.push(match owner.kind {
                OwnerKind::Impl => match facts.segs(owner.self_path).last() {
                    Some(s) => facts.name(s.name).to_string(),
                    None => "impl".to_string(),
                },
                _ => facts.name(facts.defs[owner.def as usize].name).to_string(),
            });
        }
        let module = laid.by_place.get(at).map(|&m| &laid.modules[m as usize]);
        let mut module = module.filter(|m| (m.file, m.scope) == (id.file, scope));
        if module.is_none() {
            parts.push(format!("<{}>", laid.loaded.files[id.file as usize].path));
        }
        while let Some(m) = module {
            parts.push(match m.decl {
                NO_DEF => laid.loaded.layout.crates[m.krate as usize].name.clone(),
                decl => {
                    let f = self.facts(decl.file);
                    f.name(f.defs[decl.def as usize].name).to_string()
                }
            });
            module = laid.modules.get(m.parent as usize);
        }
        parts.reverse();
        parts.join("::")
    }
}

/// A path to resolve: a site's, or a `use` leaf's.
struct At<'a> {
    scope: u32,
    within: u32,
    kind: SiteKind,
    path: PathRef,
    import: bool,
    /// The site is a call read from the tokens of a macro's arguments.
    tokens: bool,
    method: Option<&'a Site>,
}

#[derive(Clone, Copy)]
struct Place {
    module: u32,
    scope: u32,
}

/// The lookups in progress: a lookup that meets itself again contributes nothing, which gives
/// the least fixpoint of import resolution.
#[derive(Default)]
struct Guard<'w> {
    scopes: Vec<(u32, u32, &'w str, Ns)>,
    uses: Vec<(u32, u32, Ns)>,
}

/// The most lookups that may nest: imports of imports, aliases of aliases.
const MAX_DEPTH: usize = 64;

struct Resolver<'w> {
    laid: &'w Laid,
    impls: &'w [ImplRow],
    trait_names: &'w [String],
}

impl<'w> Resolver<'w> {
    fn facts(&self, file: u32) -> &'w Facts {
        self.laid.loaded.facts(file)
    }

    fn module(&self, m: u32) -> &'w Module {
        &self.laid.modules[m as usize]
    }

    fn file_of(&self, m: u32) -> &'w Facts {
        self.facts(self.module(m).file)
    }

    /// The outcomes of a site's segments at one place.
    fn site(&self, file: u32, place: Place, site: &At, out: &mut Vec<Outcome>) {
        let facts = self.facts(file);
        if site.tokens {
            return out.push(Outcome::Unknown(Reason::MacroArgs));
        }
        if let Some(call) = site.method {
            return out.push(self.method(place, call));
        }
        let ns = match site.kind {
            SiteKind::Type => Ns::Type,
            _ => Ns::Value,
        };
        let mut steps = Vec::new();
        let mut guard = Guard::default();
        let import = site.import;
        let last = self.walk(
            place,
            site.within,
            facts,
            site.path,
            ns,
            import,
            &mut guard,
            &mut steps,
        );
        let n = site.path.len as usize;
        // A walk that stops early leaves the reason on the segments after it.
        let tail = match last {
            Some(step) => step,
            None => Step::Unknown(Reason::NotFound),
        };
        steps.resize(n, tail);
        // `Buf<LEN>`: a name in a generic argument is a type first, then a const.
        if site.kind == SiteKind::Type && n == 1 && !site.import && tail == Step::External {
            let mut value = Vec::new();
            let (place, within, path) = (place, site.within, site.path);
            let found = self.walk(
                place,
                within,
                facts,
                path,
                Ns::Value,
                false,
                &mut guard,
                &mut value,
            );
            if let Some(Step::Def(id, m)) = found
                && self.facts(id.file).defs[id.def as usize].kind == Kind::Const
            {
                steps[0] = Step::Def(id, m);
            }
        }
        // An item of a type or trait of another crate may be one of an impl in the
        // repository, as `Bytes::from` or `Debug::fmt`: unknown, if a trait item has the name.
        let segs = facts.segs(site.path);
        for k in (1..n).rev() {
            let name = facts.name(segs[k].name);
            let outside = steps[k] == Step::External && steps[k - 1] == Step::External;
            if outside
                && !site.import
                && self
                    .trait_names
                    .binary_search_by(|t| t.as_str().cmp(name))
                    .is_ok()
            {
                steps[k] = Step::Unknown(Reason::TraitItem);
            }
        }
        out.extend(steps.iter().map(|&s| self.outcome(s)));
    }

    fn outcome(&self, step: Step) -> Outcome {
        match step {
            Step::Def(id, _) => Outcome::Resolved(id),
            Step::TraitFn(id) => Outcome::Dispatch(id),
            Step::Module(m) => match self.module(m).decl {
                NO_DEF => Outcome::Root(self.module(m).krate),
                decl => Outcome::Resolved(decl),
            },
            Step::External => Outcome::External,
            Step::Unknown(r) => Outcome::Unknown(r),
        }
    }

    /// Walks a path from a place. Pushes the step after each segment, and returns the last
    /// one, or `None` if the last segment names nothing in `ns`. With `import`, the path is
    /// a `use` leaf: its last segment names only what the importing module can see, because
    /// an import takes a name in each namespace where it is visible.
    #[allow(clippy::too_many_arguments)]
    fn walk(
        &self,
        place: Place,
        within: u32,
        facts: &'w Facts,
        path: PathRef,
        ns: Ns,
        import: bool,
        guard: &mut Guard<'w>,
        steps: &mut Vec<Step>,
    ) -> Option<Step> {
        let segs = facts.segs(path);
        let fail = |steps: &mut Vec<Step>, reason| {
            steps.push(Step::Unknown(reason));
            Some(Step::Unknown(reason))
        };
        if path.flags & OPAQUE != 0 || segs.is_empty() {
            return fail(steps, Reason::Opaque);
        }
        if path.flags & HEAD_BOUND != 0 {
            return fail(steps, Reason::Bound);
        }
        if guard.scopes.len() + guard.uses.len() > MAX_DEPTH {
            return fail(steps, Reason::Depth);
        }
        let seg_ns = |i: usize| if i + 1 == segs.len() { ns } else { Ns::Type };
        let name = |s: &Seg| facts.name(s.name);
        let mut step = self.head(
            place,
            within,
            name(&segs[0]),
            path.flags & ABSOLUTE != 0,
            seg_ns(0),
            guard,
        )?;
        steps.push(step);
        for (i, seg) in segs.iter().enumerate().skip(1) {
            let via = (import && i + 1 == segs.len()).then_some(place.module);
            step = match self.member(step, name(seg), seg_ns(i), via, guard) {
                Found::Is(s) => s,
                Found::Not { shadow: true } => Step::External,
                Found::Not { shadow: false } if i + 1 == segs.len() => return None,
                Found::Not { shadow: false } => Step::Unknown(Reason::NotFound),
            };
            steps.push(step);
        }
        Some(step)
    }

    /// The step of a path's first segment.
    fn head(
        &self,
        place: Place,
        within: u32,
        name: &'w str,
        absolute: bool,
        ns: Ns,
        guard: &mut Guard<'w>,
    ) -> Option<Step> {
        let module = self.module(place.module);
        if absolute {
            // `::name` is a crate.
            return (ns == Ns::Type).then(|| self.extern_crate(module.krate, name, false));
        }
        Some(match name {
            "crate" => self.root(module.krate),
            "self" => Step::Module(place.module),
            "super" => self.parent(place.module),
            "Self" => self.self_type(place, within),
            _ => self.in_scopes(place, name, ns, guard),
        })
    }

    fn root(&self, krate: u32) -> Step {
        match self.laid.roots[krate as usize] {
            NONE => Step::Unknown(Reason::ModuleFile),
            m => Step::Module(m),
        }
    }

    fn parent(&self, m: u32) -> Step {
        match self.module(m).parent {
            NONE => Step::Unknown(Reason::NotFound),
            p => Step::Module(p),
        }
    }

    /// What `Self` names in the owner `within`.
    fn self_type(&self, place: Place, within: u32) -> Step {
        if within == NONE {
            return Step::Unknown(Reason::SelfType);
        }
        let file = self.module(place.module).file;
        let owner = &self.facts(file).owners[within as usize];
        match owner.kind {
            OwnerKind::Impl => {
                let at = Place {
                    module: place.module,
                    scope: owner.scope,
                };
                self.type_of(at, NONE, owner.self_path)
            }
            _ => Step::Def(
                DefId {
                    file,
                    def: owner.def,
                },
                place.module,
            ),
        }
    }

    /// The definition that a type's path names at a place, aliases followed.
    fn type_of(&self, place: Place, within: u32, path: PathRef) -> Step {
        if path.len == 0 {
            return Step::Unknown(Reason::SelfType);
        }
        let facts = self.file_of(place.module);
        let mut guard = Guard::default();
        let step = self.walk(
            place,
            within,
            facts,
            path,
            Ns::Type,
            false,
            &mut guard,
            &mut Vec::new(),
        );
        self.unalias(step.unwrap_or(Step::Unknown(Reason::NotFound)), &mut guard)
    }

    /// Follows type aliases to the type that they name.
    fn unalias(&self, mut step: Step, guard: &mut Guard<'w>) -> Step {
        for _ in 0..MAX_DEPTH {
            let Step::Def(id, home) = step else {
                return step;
            };
            let facts = self.facts(id.file);
            let def = &facts.defs[id.def as usize];
            if def.kind != Kind::Type {
                return step;
            }
            if def.owner != NONE || def.path.len == 0 {
                return Step::Unknown(Reason::Alias);
            }
            let at = Place {
                module: home,
                scope: def.scope,
            };
            step = self
                .walk(
                    at,
                    NONE,
                    facts,
                    def.path,
                    Ns::Type,
                    false,
                    guard,
                    &mut Vec::new(),
                )
                .unwrap_or(Step::Unknown(Reason::NotFound));
        }
        Step::Unknown(Reason::Depth)
    }

    /// A name of the extern prelude of a crate. With `shadow`, an external glob import may
    /// bind the name first.
    fn extern_crate(&self, krate: u32, name: &str, shadow: bool) -> Step {
        let layout = &self.laid.loaded.layout;
        match layout.dep(krate, name) {
            Some(DepTarget::Crate(_)) if shadow => Step::Unknown(Reason::ExternalGlob),
            Some(DepTarget::Crate(c)) => self.root(c),
            Some(DepTarget::External) => Step::External,
            Some(DepTarget::Unknown) => Step::Unknown(Reason::Dependency),
            None if layout.crates[krate as usize].opaque => Step::Unknown(Reason::Manifest),
            // The standard library, the prelude or the language.
            None => Step::External,
        }
    }

    /// A lexical lookup: the scopes from the place out to its module, then the extern prelude.
    fn in_scopes(&self, place: Place, name: &'w str, ns: Ns, guard: &mut Guard<'w>) -> Step {
        let facts = self.file_of(place.module);
        let mut scope = place.scope;
        let mut shadowed = false;
        loop {
            match self.in_scope(place.module, scope, name, ns, None, guard) {
                Found::Is(Step::Def(..) | Step::Module(_)) if shadowed => {
                    return Step::Unknown(Reason::ExternalGlob);
                }
                Found::Is(step) => return step,
                Found::Not { shadow } => shadowed |= shadow,
            }
            let s = facts.scopes[scope as usize];
            if s.module {
                break;
            }
            scope = s.parent;
        }
        let krate = self.module(place.module).krate;
        match ns {
            Ns::Type => self.extern_crate(krate, name, shadowed),
            Ns::Value => Step::External,
        }
    }

    /// The step of `name` as a member of what `step` names.
    fn member(
        &self,
        step: Step,
        name: &'w str,
        ns: Ns,
        via: Option<u32>,
        guard: &mut Guard<'w>,
    ) -> Found {
        match step {
            Step::Module(m) if name == "super" => Found::Is(self.parent(m)),
            Step::Module(m) => {
                let scope = self.module(m).scope;
                self.in_scope(m, scope, name, ns, via, guard)
            }
            Step::Def(..) => Found::Is(self.assoc(step, name, ns, guard)),
            Step::TraitFn(_) => Found::Is(Step::Unknown(Reason::NotFound)),
            Step::External | Step::Unknown(_) => Found::Is(step),
        }
    }

    /// An associated item or a variant of a type or trait.
    fn assoc(&self, step: Step, name: &str, ns: Ns, guard: &mut Guard<'w>) -> Step {
        let (id, home) = match self.unalias(step, guard) {
            Step::Def(id, home) => (id, home),
            other => return other,
        };
        let facts = self.facts(id.file);
        let def = &facts.defs[id.def as usize];
        let held = |owner: u32| {
            let sym = facts.sym(name)?;
            let found = facts.defs_named(owner, facts.owners[owner as usize].scope, sym);
            Some((facts.def_index(found), found.len()))
        };
        let one = |found: Option<(u32, usize)>| match found {
            Some((def, 1)) => Some(Step::Def(DefId { file: id.file, def }, home)),
            Some((_, n)) if n > 1 => Some(Step::Unknown(Reason::Ambiguous)),
            _ => None,
        };
        match def.kind {
            Kind::Trait => match one(held(def.link)) {
                Some(Step::Def(item, _)) if facts.defs[item.def as usize].kind == Kind::Fn => {
                    Step::TraitFn(item)
                }
                Some(step) => step,
                None => Step::Unknown(Reason::TraitItem),
            },
            Kind::Enum | Kind::Struct | Kind::Union => {
                let variant = match def.kind {
                    Kind::Enum => one(held(def.link)),
                    _ => None,
                };
                variant.unwrap_or_else(|| self.impl_item(id, name, ns, None))
            }
            _ => Step::Unknown(Reason::NotFound),
        }
    }

    /// The item `name` of the impls of a type: of its inherent impls, else of its trait
    /// impls. With `method`, only functions that take `self` (or only those that do not).
    /// An impl of a trait with generic arguments does not count: a macro can write another
    /// impl of that trait for the type. An associated type of a trait impl is named by the
    /// trait's declaration of it.
    fn impl_item(&self, ty: DefId, name: &str, ns: Ns, method: Option<bool>) -> Step {
        let from = self.impls.partition_point(|i| i.ty < ty);
        let rows = self.impls[from..].iter().take_while(|i| i.ty == ty);
        // The matches in inherent impls, and those in trait impls.
        let mut found: [(Option<Step>, usize); 2] = [(None, 0), (None, 0)];
        for row in rows {
            let facts = self.facts(row.file);
            let Some(sym) = facts.sym(name) else { continue };
            let scope = facts.owners[row.owner as usize].scope;
            let defs = facts.defs_named(row.owner, scope, sym);
            let first = facts.def_index(defs);
            for (k, d) in defs.iter().enumerate() {
                let fits = match (ns, d.kind) {
                    (Ns::Value, Kind::Fn) => method.is_none_or(|m| m == (d.flags & METHOD != 0)),
                    (Ns::Value, Kind::Const) => method.is_none(),
                    (Ns::Type, Kind::Type) => true,
                    _ => false,
                };
                if !fits {
                    continue;
                }
                let id = DefId {
                    file: row.file,
                    def: first + k as u32,
                };
                let owner = &facts.owners[row.owner as usize];
                let step = match (row.has_trait, d.kind) {
                    (true, _) if owner.trait_args => Step::Unknown(Reason::TraitItem),
                    (true, Kind::Type) => self.trait_type(row.trait_, name),
                    _ => Step::Def(id, row.module),
                };
                let slot = &mut found[usize::from(row.has_trait)];
                *slot = (Some(step), slot.1 + 1);
            }
        }
        match found {
            [(Some(step), 1), _] | [(None, _), (Some(step), 1)] => step,
            [(None, _), (None, _)] => Step::Unknown(Reason::TraitItem),
            _ => Step::Unknown(Reason::Ambiguous),
        }
    }

    /// The declaration of the associated type `name` in a trait of the repository.
    fn trait_type(&self, trait_: DefId, name: &str) -> Step {
        if trait_ == NO_DEF {
            return Step::Unknown(Reason::TraitItem);
        }
        let facts = self.facts(trait_.file);
        let def = &facts.defs[trait_.def as usize];
        let found = match facts.sym(name) {
            Some(sym) if def.kind == Kind::Trait => facts.defs_named(def.link, def.scope, sym),
            _ => &[],
        };
        match found {
            [d] if d.kind == Kind::Type => Step::Def(
                DefId {
                    file: trait_.file,
                    def: facts.def_index(found),
                },
                NONE,
            ),
            _ => Step::Unknown(Reason::TraitItem),
        }
    }

    /// The lookup of a name in one scope of a module's file: its items, then its named
    /// imports, then its globs. With `via`, the lookup is a glob import from that module, and
    /// only names that it can see count.
    fn in_scope(
        &self,
        m: u32,
        scope: u32,
        name: &'w str,
        ns: Ns,
        via: Option<u32>,
        guard: &mut Guard<'w>,
    ) -> Found {
        let key = (m, scope, name, ns);
        if guard.scopes.contains(&key) {
            return Found::Not { shadow: false };
        }
        if guard.scopes.len() + guard.uses.len() > MAX_DEPTH {
            return Found::Is(Step::Unknown(Reason::Depth));
        }
        guard.scopes.push(key);
        let found = self.in_scope_once(m, scope, name, ns, via, guard);
        guard.scopes.pop();
        found
    }

    fn in_scope_once(
        &self,
        m: u32,
        scope: u32,
        name: &'w str,
        ns: Ns,
        via: Option<u32>,
        guard: &mut Guard<'w>,
    ) -> Found {
        let module = self.module(m);
        let facts = self.facts(module.file);
        let visible = |vis: Vis| match via {
            Some(from) => self.visible(vis, m, from),
            None => Some(true),
        };
        let mut bound: Option<Step> = None;
        if let Some(sym) = facts.sym(name) {
            let defs = facts.defs_named(NONE, scope, sym);
            let first = facts.def_index(defs);
            for (k, d) in defs.iter().enumerate() {
                let fits = match ns {
                    Ns::Type => matches!(
                        d.kind,
                        Kind::Mod
                            | Kind::Struct
                            | Kind::Enum
                            | Kind::Union
                            | Kind::Trait
                            | Kind::Type
                    ),
                    Ns::Value => {
                        matches!(d.kind, Kind::Fn | Kind::Const | Kind::Static)
                            || (d.kind == Kind::Struct && d.flags & CTOR != 0)
                    }
                };
                if !fits {
                    continue;
                }
                let id = DefId {
                    file: module.file,
                    def: first + k as u32,
                };
                match visible(d.vis) {
                    Some(false) => {}
                    None => merge(&mut bound, Step::Unknown(Reason::Visibility)),
                    Some(true) if d.kind == Kind::Mod => merge(&mut bound, self.child(m, id)),
                    Some(true) => merge(&mut bound, Step::Def(id, m)),
                }
            }
            if bound.is_none() {
                let uses = facts.uses_named(scope, sym);
                let first =
                    (uses.as_ptr() as usize - facts.uses.as_ptr() as usize) / size_of::<Use>();
                for (k, u) in uses.iter().enumerate() {
                    if visible(u.vis) == Some(false) {
                        continue;
                    }
                    let at = Place { module: m, scope };
                    let key = (module.file, (first + k) as u32, ns);
                    if let Some(step) = self.import(at, facts, u, key, ns, guard) {
                        let step = match visible(u.vis) {
                            None => Step::Unknown(Reason::Visibility),
                            _ => step,
                        };
                        merge(&mut bound, step);
                    }
                }
            }
        }
        if let Some(step) = bound {
            return Found::Is(step);
        }
        if facts.scopes[scope as usize].macros {
            return Found::Is(Step::Unknown(Reason::Macro));
        }
        // Globs. A name that one glob gives for certain is the answer; where two give
        // different items, a use of the name does not compile.
        let globs = facts.uses_named(scope, NONE);
        let first = (globs.as_ptr() as usize - facts.uses.as_ptr() as usize) / size_of::<Use>();
        let (mut given, mut unknown, mut shadow): (Option<Step>, Option<Reason>, bool) =
            (None, None, false);
        for (k, u) in globs.iter().enumerate() {
            if visible(u.vis) != Some(true) {
                continue;
            }
            let at = Place { module: m, scope };
            let key = (module.file, (first + k) as u32, Ns::Type);
            // A glob whose own path is being resolved gives it no name: the least fixpoint.
            if guard.uses.contains(&key) {
                continue;
            }
            let found = match self.import(at, facts, u, key, Ns::Type, guard) {
                Some(Step::Module(g)) => {
                    let s = self.module(g).scope;
                    self.in_scope(g, s, name, ns, Some(m), guard)
                }
                Some(Step::Def(id, home)) => match self.variant(id, home, name) {
                    Some(step) => Found::Is(step),
                    None => Found::Not { shadow: false },
                },
                Some(Step::External) => Found::Not { shadow: true },
                Some(Step::TraitFn(_)) => Found::Not { shadow: false },
                Some(Step::Unknown(r)) => Found::Is(Step::Unknown(r)),
                None => Found::Is(Step::Unknown(Reason::Glob)),
            };
            match found {
                Found::Is(Step::Unknown(r)) => unknown = Some(unknown.unwrap_or(r)),
                Found::Is(step) => merge(&mut given, step),
                Found::Not { shadow: s } => shadow |= s,
            }
        }
        match (given, unknown) {
            (Some(step), _) => Found::Is(step),
            // The unknown glob may bind the name: `Glob`, whatever stopped the lookup there.
            (None, Some(_)) => Found::Is(Step::Unknown(Reason::Glob)),
            (None, None) => Found::Not { shadow },
        }
    }

    /// The variant `name` of an enum, for a glob import of the enum.
    fn variant(&self, id: DefId, home: u32, name: &str) -> Option<Step> {
        let facts = self.facts(id.file);
        let def = &facts.defs[id.def as usize];
        if def.kind != Kind::Enum {
            return None;
        }
        let found = facts.defs_named(def.link, def.scope, facts.sym(name)?);
        match found.len() {
            0 => None,
            1 => Some(Step::Def(
                DefId {
                    file: id.file,
                    def: facts.def_index(found),
                },
                home,
            )),
            _ => Some(Step::Unknown(Reason::Ambiguous)),
        }
    }

    /// What a `use` leaf names in `ns`. `None` if it names nothing there, or if this import
    /// is already being resolved.
    fn import(
        &self,
        at: Place,
        facts: &'w Facts,
        u: &Use,
        key: (u32, u32, Ns),
        ns: Ns,
        guard: &mut Guard<'w>,
    ) -> Option<Step> {
        if guard.uses.contains(&key) {
            return None;
        }
        guard.uses.push(key);
        let step = self.walk(at, NONE, facts, u.path, ns, true, guard, &mut Vec::new());
        guard.uses.pop();
        step
    }

    /// The module of a `mod` item of the module `m`.
    fn child(&self, m: u32, decl: DefId) -> Step {
        let children = &self.laid.children;
        match children.binary_search_by(|c| (c.0, c.1).cmp(&(m, decl))) {
            Ok(i) => Step::Module(children[i].2),
            Err(_) => Step::Unknown(Reason::ModuleFile),
        }
    }

    /// Whether a name with visibility `vis` in module `owner` can be seen from module `from`.
    /// `None` if that is not known.
    fn visible(&self, vis: Vis, owner: u32, from: u32) -> Option<bool> {
        let same_crate = self.module(owner).krate == self.module(from).krate;
        let within = |top: u32| {
            let mut m = from;
            while m != NONE {
                if m == top {
                    return true;
                }
                m = self.module(m).parent;
            }
            false
        };
        match vis {
            Vis::Pub => Some(true),
            Vis::Crate => Some(same_crate),
            Vis::Private => Some(same_crate && within(owner)),
            Vis::Super => Some(same_crate && within(self.module(owner).parent)),
            Vis::In if same_crate => None,
            Vis::In => Some(false),
        }
    }

    /// The outcome of a method call: exact where the receiver's type is declared.
    fn method(&self, place: Place, site: &Site) -> Outcome {
        let facts = self.file_of(place.module);
        let name = facts.name(facts.segs(site.path)[0].name);
        let unknown = Outcome::Unknown(Reason::Method);
        // The receiver's type, and whether it is a trait object.
        let (ty, dynamic) = match site.recv {
            Recv::Other | Recv::Tokens => return unknown,
            Recv::SelfValue => (self.self_type(place, site.within), false),
            Recv::Typed => (self.type_of(place, site.within, site.recv_path), false),
            Recv::TypedDyn => (self.type_of(place, site.within, site.recv_path), true),
            Recv::SelfField => {
                let Step::Def(ty, home) =
                    self.unalias(self.self_type(place, site.within), &mut Guard::default())
                else {
                    return unknown;
                };
                let f = self.facts(ty.file);
                let def = &f.defs[ty.def as usize];
                let field = facts.name(facts.segs(site.recv_path)[0].name);
                let fields = match (def.kind, f.sym(field)) {
                    (Kind::Struct | Kind::Union, Some(sym)) => {
                        f.defs_named(def.link, def.scope, sym)
                    }
                    _ => &[],
                };
                let [field] = fields else {
                    return unknown;
                };
                let at = Place {
                    module: home,
                    scope: def.scope,
                };
                (
                    self.type_of(at, def.link, field.path),
                    field.flags & DYN != 0,
                )
            }
        };
        let Step::Def(ty, _) = ty else {
            return unknown;
        };
        let def = &self.facts(ty.file).defs[ty.def as usize];
        match (def.kind, dynamic) {
            (Kind::Trait, _) => {
                let f = self.facts(ty.file);
                let found = match f.sym(name) {
                    Some(sym) => f.defs_named(def.link, def.scope, sym),
                    None => &[],
                };
                match found {
                    [d] if d.kind == Kind::Fn && d.flags & METHOD != 0 => {
                        let id = DefId {
                            file: ty.file,
                            def: f.def_index(found),
                        };
                        match (dynamic, site.recv) {
                            // `self.m()` in the trait itself names the trait's method.
                            (false, Recv::SelfValue) => Outcome::Resolved(id),
                            (true, _) => Outcome::Dispatch(id),
                            _ => unknown,
                        }
                    }
                    _ => unknown,
                }
            }
            (Kind::Struct | Kind::Enum | Kind::Union, false) => {
                match self.impl_item(ty, name, Ns::Value, Some(true)) {
                    Step::Def(id, _) => Outcome::Resolved(id),
                    Step::Unknown(Reason::Ambiguous) => Outcome::Unknown(Reason::Ambiguous),
                    _ => unknown,
                }
            }
            _ => unknown,
        }
    }
}

/// Adds a binding of one name: two bindings that differ leave the name ambiguous.
fn merge(bound: &mut Option<Step>, step: Step) {
    *bound = Some(match *bound {
        None => step,
        Some(b) if b == step => b,
        Some(_) => Step::Unknown(Reason::Ambiguous),
    })
}

/// A site's kind as text.
pub fn kind_str(kind: SiteKind) -> &'static str {
    match kind {
        SiteKind::Call => "call",
        SiteKind::Value => "value",
        SiteKind::Type => "type",
        SiteKind::Method => "method",
    }
}
