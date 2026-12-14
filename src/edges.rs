//! Edge queries over a [`World`]: callers, callees, resolved references, the definition at a
//! position, and every occurrence of a revision. All of them read [`occurrences`].

use crate::{
    facts::{ABSOLUTE, Facts, NONE, PathRef, Seg, SiteKind},
    resolve::{DefId, Outcome, Reason, World},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OccKind {
    Site(SiteKind),
    /// A segment of a `use` path.
    Use,
    /// The last segment of a `use` path, for the value that it names beside a type or module.
    UseValue,
}

impl OccKind {
    pub fn as_str(self) -> &'static str {
        match self {
            OccKind::Site(SiteKind::Call) => "call",
            OccKind::Site(SiteKind::Value) => "value",
            OccKind::Site(SiteKind::Type) => "type",
            OccKind::Site(SiteKind::Method) => "method",
            OccKind::Use => "use",
            OccKind::UseValue => "use-value",
        }
    }

    fn is_call(self) -> bool {
        matches!(self, OccKind::Site(SiteKind::Call | SiteKind::Method))
    }
}

/// One path segment of a site or a `use`, with what it names.
#[derive(Clone, Copy, Debug)]
pub struct Occurrence {
    pub file: u32,
    pub seg: Seg,
    /// The last segment of its path: what the path as a whole names.
    pub last: bool,
    pub kind: OccKind,
    /// The innermost definition around the site, or [`NONE`].
    pub owner: u32,
    /// The index of the site in its file, or of the `use` leaf.
    pub index: u32,
    pub outcome: Outcome,
}

/// Calls `f` for each occurrence in `files`, in file order. With `names`, only the
/// occurrences whose segment is one of those names, and files without the names are skipped.
///
/// In a file with expanded macro calls, a token of a call that the macro writes several times
/// is one occurrence, whose outcome is unknown where the copies differ; and an outcome that
/// names an item whose name the macro wrote is unknown, since it has no place in the file.
pub fn occurrences(
    world: &World,
    files: std::ops::Range<u32>,
    names: Option<&[String]>,
    mut f: impl FnMut(Occurrence),
) {
    let expanded = &world.laid.loaded.expanded;
    let mut held: Vec<Occurrence> = Vec::new();
    for file in files {
        if expanded.binary_search_by_key(&file, |e| e.file).is_err() {
            occurrences_of(world, file, names, &mut |mut o: Occurrence| {
                o.outcome = world.placed(o.outcome);
                f(o)
            });
            continue;
        }
        held.clear();
        occurrences_of(world, file, names, &mut |mut o: Occurrence| {
            o.outcome = world.placed(o.outcome);
            held.push(o);
        });
        // The copies of a token, merged into the first in the order of the file's listing.
        let key = |o: &Occurrence| (o.seg.line, o.seg.col, o.kind.as_str(), o.last);
        let mut order: Vec<u32> = (0..held.len() as u32).collect();
        order.sort_by_key(|&i| (key(&held[i as usize]), i));
        let mut lead = vec![None; held.len()];
        for same in order.chunk_by(|&a, &b| key(&held[a as usize]) == key(&held[b as usize])) {
            let first = &held[same[0] as usize];
            let differs = same
                .iter()
                .any(|&c| held[c as usize].outcome != first.outcome);
            lead[same[0] as usize] = Some(differs);
        }
        for (o, differs) in held.iter().zip(&lead) {
            match differs {
                Some(true) => f(Occurrence {
                    outcome: Outcome::Unknown(Reason::Copies),
                    ..*o
                }),
                Some(false) => f(*o),
                None => {}
            }
        }
    }
}

fn occurrences_of(
    world: &World,
    file: u32,
    names: Option<&[String]>,
    f: &mut impl FnMut(Occurrence),
) {
    let mut outs = Vec::new();
    let mut values = Vec::new();
    {
        let facts = world.facts(file);
        let wanted: Option<Vec<u32>> =
            names.map(|names| names.iter().filter_map(|n| facts.sym(n)).collect());
        if wanted.as_ref().is_some_and(Vec::is_empty) {
            return;
        }
        let keep = |s: &Seg| wanted.as_ref().is_none_or(|w| w.contains(&s.name));
        for (i, site) in facts.sites.iter().enumerate() {
            let segs = facts.segs(site.path);
            if !segs.iter().any(keep) {
                continue;
            }
            world.site(file, i as u32, &mut outs);
            // A segment that a macro's transcriber wrote has no place in the file (line 0).
            for (k, seg) in segs
                .iter()
                .enumerate()
                .filter(|(_, s)| keep(s) && !keyword(facts, s) && s.line != 0)
            {
                f(Occurrence {
                    file,
                    seg: *seg,
                    last: k + 1 == segs.len(),
                    kind: OccKind::Site(site.kind),
                    owner: site.owner,
                    index: i as u32,
                    outcome: outs[k],
                });
            }
        }
        for (i, u) in facts.uses.iter().enumerate() {
            let segs = facts.segs(u.path);
            if !segs.iter().any(keep) {
                continue;
            }
            // A `use` leaf names an item in each namespace that has it.
            world.use_leaf(file, u, false, &mut outs);
            world.use_leaf(file, u, true, &mut values);
            for (k, seg) in segs
                .iter()
                .enumerate()
                .filter(|(_, s)| keep(s) && !keyword(facts, s) && s.line != 0)
            {
                let last = k + 1 == segs.len();
                let mut emit = |kind, outcome| {
                    f(Occurrence {
                        file,
                        seg: *seg,
                        last,
                        kind,
                        owner: NONE,
                        index: i as u32,
                        outcome,
                    })
                };
                let resolved = |o: &Outcome| matches!(o, Outcome::Resolved(_));
                match (last && u.name != NONE, outs[k], values[k]) {
                    (true, t, v) if resolved(&t) && resolved(&v) && t != v => {
                        emit(OccKind::Use, t);
                        emit(OccKind::UseValue, v);
                    }
                    // Two types of that name, under two `cfg`s: the value is of one of them.
                    (true, t @ Outcome::Unknown(Reason::Ambiguous), _) => emit(OccKind::Use, t),
                    (true, t, v) if !resolved(&t) && resolved(&v) => emit(OccKind::Use, v),
                    (true, Outcome::Unknown(Reason::NotFound), v) => emit(OccKind::Use, v),
                    (_, t, _) => emit(OccKind::Use, t),
                }
            }
        }
    }
}

pub fn all_files(world: &World) -> std::ops::Range<u32> {
    0..world.files().len() as u32
}

/// `self`, `super`, `crate` and `Self` name no definition of their own.
fn keyword(facts: &Facts, seg: &Seg) -> bool {
    matches!(facts.name(seg.name), "self" | "super" | "crate" | "Self")
}

/// A path as written.
pub fn path_text(facts: &Facts, path: PathRef) -> String {
    let names: Vec<&str> = facts
        .segs(path)
        .iter()
        .map(|s| facts.name(s.name))
        .collect();
    let lead = if path.flags & ABSOLUTE != 0 { "::" } else { "" };
    format!("{lead}{}", names.join("::"))
}

/// The definitions that an item spec names: a name, or the end of a path such as
/// `Type::method` or `krate::module::function`. Fields and macros are not items here.
pub fn find_defs(world: &World, spec: &str) -> Vec<DefId> {
    let want: Vec<&str> = spec
        .split("::")
        .map(|s| s.strip_prefix("r#").unwrap_or(s))
        .collect();
    let name = want.last().copied().unwrap_or_default();
    let named = world.defs_named(name).iter().copied();
    named
        .filter(|&id| {
            let path = world.path_of(id);
            let have: Vec<&str> = path.split("::").collect();
            have.ends_with(&want)
        })
        .collect()
}

/// `name`, and every name that a `use .. as alias` gives it, in any file.
pub fn aliases(world: &World, name: &str) -> Vec<String> {
    let mut names = vec![name.to_string()];
    let mut next = 0;
    while next < names.len() {
        for file in 0..world.files().len() as u32 {
            let facts = world.facts(file);
            let Some(sym) = facts.sym(&names[next]) else {
                continue;
            };
            for u in &facts.uses {
                let renamed = u.name != NONE
                    && u.name != sym
                    && facts.segs(u.path).last().is_some_and(|s| s.name == sym);
                let alias = facts.name(if renamed { u.name } else { sym });
                if !names.iter().any(|n| n == alias) {
                    names.push(alias.to_string());
                }
            }
        }
        next += 1;
    }
    names
}

/// A place in a file, and the definition around it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct At {
    pub file: u32,
    pub line: u32,
    pub col: u32,
    pub owner: u32,
}

impl At {
    fn of(o: &Occurrence) -> At {
        At {
            file: o.file,
            line: o.seg.line,
            col: o.seg.col,
            owner: o.owner,
        }
    }
}

/// How a call reaches its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Via {
    /// A path that is not called: a type, a value, a `use`.
    Path,
    Call,
    Method,
    /// A call of an impl's function, for the trait's function that it implements.
    Impl,
    /// A method call on a trait object, whose trait this impl implements.
    Dispatch,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Path => "path",
            Via::Call => "call",
            Via::Method => "method",
            Via::Impl => "impl",
            Via::Dispatch => "dispatch",
        }
    }
}

/// The references to the definitions of one name.
pub struct Refs {
    /// Each definition with its exact references, sorted.
    pub targets: Vec<(DefId, Vec<(At, Via)>)>,
    /// The sites of that name with no exact answer.
    pub unknown: Vec<(At, Reason)>,
    /// How many sites of that name are names of another crate.
    pub external: usize,
}

/// The references to the definitions that `spec` names. With `calls`, only calls.
pub fn refs(world: &World, spec: &str, calls: bool) -> Refs {
    let defs = find_defs(world, spec);
    let name = spec.rsplit("::").next().unwrap_or(spec);
    let name = name.strip_prefix("r#").unwrap_or(name);
    let names = aliases(world, name);
    let mut targets: Vec<(DefId, Vec<(At, Via)>)> = defs.iter().map(|&d| (d, Vec::new())).collect();
    let mut refs = Refs {
        targets: Vec::new(),
        unknown: Vec::new(),
        external: 0,
    };
    // The functions of impls that implement a target, with that target, sorted.
    let mut implements: Vec<(DefId, DefId)> = defs
        .iter()
        .filter(|&&d| world.is_trait_fn(d))
        .flat_map(|&d| world.dispatch(d).into_iter().map(move |i| (i, d)))
        .collect();
    implements.sort_unstable();
    // The trait methods whose calls through a trait object can run a target.
    let mut dispatch: Vec<(DefId, Vec<DefId>)> = Vec::new();
    occurrences(world, all_files(world), Some(&names), |o| {
        // A function that is named as a value may be called from there: `map(f)`.
        let value = calls && o.last && o.kind == OccKind::Site(SiteKind::Value);
        if calls && !(o.last && o.kind.is_call()) && !value {
            return;
        }
        let via = match o.kind {
            OccKind::Site(SiteKind::Method) => Via::Method,
            OccKind::Site(SiteKind::Call) => Via::Call,
            _ => Via::Path,
        };
        let mut add = |id: DefId, via| {
            if let Some(t) = targets.iter_mut().find(|t| t.0 == id) {
                t.1.push((At::of(&o), via));
            }
        };
        let written = world.facts(o.file).name(o.seg.name) == name;
        if value {
            let names_target = |id: DefId| {
                let from = implements.partition_point(|&(i, _)| i < id);
                targets.iter().any(|t| t.0 == id) || implements.get(from).is_some_and(|i| i.0 == id)
            };
            match o.outcome {
                Outcome::Resolved(id) if names_target(id) => {
                    refs.unknown.push((At::of(&o), Reason::NotCalled));
                }
                // A local of that name is not the function.
                Outcome::Unknown(r) if written && r != Reason::Bound => {
                    refs.unknown.push((At::of(&o), r));
                }
                _ => {}
            }
            return;
        }
        match o.outcome {
            Outcome::Resolved(id) => {
                add(id, via);
                let from = implements.partition_point(|&(i, _)| i < id);
                for &(_, target) in implements[from..].iter().take_while(|&&(i, _)| i == id) {
                    add(target, Via::Impl);
                }
            }
            Outcome::Dispatch(method) => {
                add(method, via);
                let impls = match dispatch.iter().position(|d| d.0 == method) {
                    Some(i) => &dispatch[i].1,
                    None => {
                        dispatch.push((method, world.dispatch(method)));
                        &dispatch.last().expect("pushed").1
                    }
                };
                for &id in impls {
                    add(id, Via::Dispatch);
                }
            }
            Outcome::Unknown(r) if written => refs.unknown.push((At::of(&o), r)),
            Outcome::External if written => refs.external += 1,
            _ => {}
        }
    });
    for t in &mut targets {
        t.1.sort_unstable();
        t.1.dedup();
    }
    refs.targets = targets;
    refs
}

/// One call inside an item.
pub struct Callee {
    pub line: u32,
    pub col: u32,
    /// The path or `.method` as written.
    pub text: String,
    pub outcome: Outcome,
}

/// The calls inside each definition that `spec` names, in file order.
pub fn callees(world: &World, spec: &str) -> Vec<(DefId, Vec<Callee>)> {
    let mut outs = Vec::new();
    find_defs(world, spec)
        .into_iter()
        .map(|id| {
            let facts = world.facts(id.file);
            let mut calls = Vec::new();
            let inside = facts.sites.iter().enumerate();
            for (i, site) in inside.filter(|(_, s)| s.owner == id.def) {
                if !matches!(site.kind, SiteKind::Call | SiteKind::Method) {
                    continue;
                }
                world.site(id.file, i as u32, &mut outs);
                let last = facts.segs(site.path).last().expect("a site has a segment");
                // Written by a macro's transcriber: no place in the file.
                if last.line == 0 {
                    continue;
                }
                // A call that a macro writes several times is listed once.
                if calls
                    .last()
                    .is_some_and(|c: &Callee| (c.line, c.col) == (last.line, last.col))
                {
                    continue;
                }
                let text = path_text(facts, site.path);
                calls.push(Callee {
                    line: last.line,
                    col: last.col,
                    text: match site.kind {
                        SiteKind::Method => format!(".{text}"),
                        _ => text,
                    },
                    outcome: world.placed(*outs.last().expect("one outcome per segment")),
                });
            }
            (id, calls)
        })
        .collect()
}

/// What the segments at a line of a file name. With `name`, only segments of that name; with
/// `col`, only the one at that 0-based byte column.
pub fn at(
    world: &World,
    file: u32,
    line: u32,
    col: Option<u32>,
    name: Option<&str>,
) -> Vec<Occurrence> {
    let facts = world.facts(file);
    let mut out = Vec::new();
    occurrences(world, file..file + 1, None, |o| {
        if o.seg.line == line
            && col.is_none_or(|c| c == o.seg.col)
            && name.is_none_or(|n| facts.name(o.seg.name) == n)
        {
            out.push(o);
        }
    });
    out
}
