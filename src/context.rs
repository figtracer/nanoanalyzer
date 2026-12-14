//! `context`: what an agent needs to edit an item, in a token budget. The item's source, the
//! signatures of what it calls and names and of what calls it, the tests that reach it, and the
//! commits that changed it, ranked: certain before possible, near before far. The answer is cut
//! at entries, never inside one, and says what it left out.
//!
//! The first answer is brief: the target's signature, its direct callers and callees as
//! signatures, and the names of its tests. A part (`source`, `callers`, `callees`, `tests`,
//! `history`, or `all`) gives that part in full.
//!
//! It runs the same functions as `callers`, `callees`, `tests` and `item-diff`.

use std::io::{self, Write};

use crate::{
    budget::tokens,
    cli::Session,
    edges::{self, OccKind},
    facts::SiteKind,
    impact::{Level, Pick, Side},
    json::js,
    outline::{Item, Kind},
    query::{self, Change},
    resolve::{DefId, Outcome, Reason, World},
    source::ObjectId,
};

/// The budget of text answers when none is given, in tokens (see [`crate::budget`]); that of
/// the `all` part of a context.
pub const DEFAULT_BUDGET: usize = 8000;

/// The budget of the brief first answer when none is given.
const BRIEF_BUDGET: usize = 800;
/// The budget of one part when none is given.
const PART_BUDGET: usize = 4000;
/// Direct callers, and callees, that the brief lists, each.
const BRIEF_RELATED: usize = 6;
/// Test names that the brief lists.
const BRIEF_TESTS: usize = 8;

/// What a context answers: the brief first answer, one part in full, or all parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    Brief,
    Source,
    Callers,
    Callees,
    Tests,
    History,
    All,
}

impl Part {
    /// The names a caller can ask for, in the order the brief offers them.
    pub const NAMES: &str = "source, callers, callees, tests, history, all";

    pub fn parse(s: &str) -> Option<Part> {
        Some(match s {
            "brief" => Part::Brief,
            "source" => Part::Source,
            "callers" => Part::Callers,
            "callees" => Part::Callees,
            "tests" => Part::Tests,
            "history" => Part::History,
            "all" => Part::All,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Part::Brief => "brief",
            Part::Source => "source",
            Part::Callers => "callers",
            Part::Callees => "callees",
            Part::Tests => "tests",
            Part::History => "history",
            Part::All => "all",
        }
    }

    /// The budget when none is given.
    pub fn budget(self) -> usize {
        match self {
            Part::Brief => BRIEF_BUDGET,
            Part::All => DEFAULT_BUDGET,
            _ => PART_BUDGET,
        }
    }

    /// The part that holds a section.
    fn of(section: Section) -> Part {
        match section {
            Section::Source => Part::Source,
            Section::Callees | Section::Types | Section::PossibleCallees => Part::Callees,
            Section::Callers | Section::PossibleCallers => Part::Callers,
            Section::Tests | Section::Coverage | Section::PossibleTests => Part::Tests,
            Section::History => Part::History,
        }
    }

    /// How many entries of a section the brief lists.
    fn brief_room(e: &Entry) -> usize {
        match e.section {
            Section::Source => usize::MAX,
            Section::Callers if e.distance == 1 => BRIEF_RELATED,
            Section::Callees => BRIEF_RELATED,
            Section::Tests => BRIEF_TESTS,
            _ => 0,
        }
    }
}

/// The commits that changed the target's file that `context` looks at, newest first.
const HISTORY: usize = 5;

/// Walk steps from a test to the item past which tests and callers are left out.
const MAX_DISTANCE: u32 = 8;

/// What to give the context of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// An item by name or the end of its path, as `callers` takes it.
    Item(String),
    /// The innermost item around a line of a file.
    Line(String, u32),
    /// The items that a range changed or added, at its end.
    Range(String, String),
}

impl Target {
    /// `a..b` is a range, `path:line` a line, anything else an item.
    pub fn parse(s: &str) -> Target {
        if let Some((a, b)) = s.split_once("..")
            && !a.is_empty()
            && !b.is_empty()
            && !b.starts_with('.')
        {
            return Target::Range(a.to_string(), b.to_string());
        }
        if let Some((path, line)) = s.rsplit_once(':')
            && !path.ends_with(':')
            && let Ok(line) = line.parse()
        {
            return Target::Line(path.to_string(), line);
        }
        Target::Item(s.to_string())
    }

    /// The items that the target names at `tree`, the end of a range for a range.
    pub fn find(self, s: &mut Session, tree: &str, rev: &str) -> io::Result<Found> {
        let missing = |what: String| io::Error::new(io::ErrorKind::NotFound, what);
        let mut items: Vec<(String, Item)> = Vec::new();
        let mut ids: Vec<DefId> = Vec::new();
        match &self {
            Target::Item(spec) => {
                ids = edges::find_defs(s.loads.world(&mut s.ix, tree)?, spec);
                if ids.is_empty() {
                    return Err(missing(format!("no item `{spec}` at {rev}")));
                }
            }
            Target::Line(path, line) => {
                let blob =
                    s.ix.find_file(tree, path)?
                        .ok_or_else(|| missing(format!("no .rs file `{path}` at {rev}")))?;
                let text = s.ix.blob(&blob)?;
                let (from, to) = line_span(&text, *line)
                    .ok_or_else(|| missing(format!("no line {line} in `{path}` at {rev}")))?;
                let outline = s.ix.outline_at(&blob, path)?;
                let around = outline
                    .items
                    .into_iter()
                    .filter(|it| it.start < to && it.end > from && it.kind != Kind::Use)
                    .min_by_key(|it| it.end - it.start)
                    .ok_or_else(|| missing(format!("no item at {path}:{line}")))?;
                items.push((path.clone(), around));
            }
            Target::Range(from, _) => {
                let old = s.ix.source.resolve_tree(from)?;
                for f in query::item_diff(&mut s.ix, &old, tree)?.files {
                    for c in f.changes {
                        if let Change::Added(it)
                        | Change::Changed { new: it, .. }
                        | Change::Moved { new: it, .. } = c
                        {
                            items.push((f.path.clone(), it));
                        }
                    }
                }
            }
        }
        let world = s.loads.world(&mut s.ix, tree)?;
        for (path, it) in &items {
            if let Some(id) = def_of(world, path, it) {
                ids.push(id);
            }
        }
        let mut focus = Vec::new();
        for id in ids {
            let file = &world.files()[id.file as usize];
            let (path, blob) = (file.path.clone(), file.blob.clone());
            let d = world.def(id);
            let name = world.facts(id.file).name(d.name).to_string();
            let item =
                s.ix.outline_at(&blob, &path)?
                    .items
                    .into_iter()
                    .find(|it| it.line == d.line && it.name == name);
            focus.push(Focus {
                id: Some(id),
                path,
                blob,
                item,
            });
        }
        // Items that the resolver does not define, such as an impl, still give their source.
        for (path, it) in items {
            if !focus.iter().any(|f| f.item.as_ref() == Some(&it)) {
                let blob = s.ix.find_file(tree, &path)?.expect("listed by the outline");
                focus.push(Focus {
                    id: None,
                    path,
                    blob,
                    item: Some(it),
                });
            }
        }
        Ok(Found {
            tree: tree.to_string(),
            rev: rev.to_string(),
            focus,
        })
    }
}

/// The byte span of a 1-based line, without its newline.
fn line_span(text: &[u8], line: u32) -> Option<(u32, u32)> {
    let mut start = 0;
    for _ in 1..line {
        start += text[start..].iter().position(|&b| b == b'\n')? + 1;
    }
    if line == 0 || start > text.len() {
        return None;
    }
    let end = text[start..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(text.len(), |n| start + n);
    Some((start as u32, end.max(start + 1) as u32))
}

/// The resolver's definition of an outline item.
fn def_of(world: &World, path: &str, it: &Item) -> Option<DefId> {
    let file = world
        .files()
        .binary_search_by(|f| f.path.as_str().cmp(path))
        .ok()? as u32;
    let facts = world.facts(file);
    let def = facts
        .defs
        .iter()
        .position(|d| d.line == it.line && facts.name(d.name) == it.name)?;
    Some(DefId {
        file,
        def: def as u32,
    })
}

/// One item to give the context of.
pub struct Focus {
    id: Option<DefId>,
    path: String,
    blob: ObjectId,
    item: Option<Item>,
}

/// The items of a target.
pub struct Found {
    tree: ObjectId,
    rev: String,
    focus: Vec<Focus>,
}

impl Found {
    /// The outline items of the target, with their files.
    pub fn items(&self) -> Vec<(String, Item)> {
        let with = |f: &Focus| f.item.clone().map(|it| (f.path.clone(), it));
        self.focus.iter().filter_map(with).collect()
    }
}

/// The parts of a context, in the order they print.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Source,
    Callees,
    Types,
    Callers,
    Tests,
    Coverage,
    History,
    PossibleCallers,
    PossibleTests,
    PossibleCallees,
}

impl Section {
    pub fn as_str(self) -> &'static str {
        match self {
            Section::Source => "source",
            Section::Callees => "callees",
            Section::Types => "types",
            Section::Callers => "callers",
            Section::Tests => "tests",
            Section::Coverage => "coverage",
            Section::History => "history",
            Section::PossibleCallees => "possible callees",
            Section::PossibleCallers => "possible callers",
            Section::PossibleTests => "possible tests",
        }
    }
}

/// One whole entry of a context: what the budget keeps or leaves out.
#[derive(Clone, Debug)]
pub struct Entry {
    pub section: Section,
    /// Steps from the target: 0 for its source, 1 for what it calls and what calls it.
    pub distance: u32,
    /// The item it is about, and where it is.
    pub item: String,
    pub path: String,
    pub line: u32,
    pub text: String,
    /// A shorter text that keeps the entry when the whole one does not fit: a source's
    /// signature.
    pub short: Option<String>,
    /// A possible entry that ranks with the certain ones: a group of tests that holds a
    /// certain one.
    pub sure: bool,
}

impl Entry {
    /// Where the entry ranks: certain before possible, then near before far, then by section.
    fn rank(&self) -> (bool, u32, Section) {
        match self.section {
            // A guess by name: only what room is left.
            Section::PossibleCallees => (true, u32::MAX, self.section),
            Section::PossibleCallers | Section::PossibleTests => {
                (!self.sure, self.distance, self.section)
            }
            _ => (false, self.distance, self.section),
        }
    }
}

/// A target with every entry it could give.
pub struct Gathered {
    rev: String,
    targets: usize,
    entries: Vec<Entry>,
}

impl Found {
    /// Gathers the entries of every focus item: through the resolver, the walk of `tests`, and
    /// the item-diffs of the latest commits of its file.
    pub fn gather(self, s: &mut Session) -> io::Result<Gathered> {
        let mut entries = Vec::new();
        let side = s.loads.take_side(&mut s.ix, &self.tree)?;
        let world = &side.world;
        for f in &self.focus {
            let source = s.ix.blob(&f.blob)?;
            let (name, line, text, short) = match (&f.item, f.id) {
                (Some(it), _) => {
                    // From the start of the line, so the first line keeps its indent.
                    let start = source[..it.start as usize]
                        .iter()
                        .rposition(|&b| b == b'\n')
                        .map_or(0, |n| n + 1);
                    let bytes = &source[start..it.end as usize];
                    let text = String::from_utf8_lossy(bytes).into_owned();
                    (
                        it.qualified_name(),
                        it.line,
                        text,
                        Some(it.signature.clone()),
                    )
                }
                (None, Some(id)) => {
                    let d = world.def(id);
                    let (from, to) = line_span(&source, d.line).unwrap_or((0, 0));
                    let text = String::from_utf8_lossy(&source[from as usize..to as usize]);
                    (world.path_of(id), d.line, text.trim().to_string(), None)
                }
                (None, None) => continue,
            };
            entries.push(Entry {
                section: Section::Source,
                distance: 0,
                item: name,
                path: f.path.clone(),
                line,
                text,
                short,
                sure: false,
            });
            if let Some(id) = f.id {
                // The lines of the item's source: the functions declared in it are its own.
                let lines = f
                    .item
                    .as_ref()
                    .map_or((d_line(world, id), d_line(world, id)), |it| {
                        let at = |b: u32| {
                            1 + source[..b as usize].iter().filter(|&&c| c == b'\n').count()
                        };
                        (at(it.start) as u32, at(it.end) as u32)
                    });
                related(s, world, id, lines, &mut entries)?;
            }
        }
        // Tests and farther callers: the walk of `tests` from the items, as if they changed.
        let items: Vec<(String, Item)> = self
            .focus
            .iter()
            .filter_map(|f| Some((f.path.clone(), f.item.clone()?)))
            .collect();
        let empty = Side::load(&mut s.ix, empty_tree(&self.tree))?;
        let selection = side.reach_items(empty, &items);
        {
            let side = &selection.cone.scoped.sides.new;
            let reached = &selection.cone.new;
            let steps = |p: &Pick| p.reason.matches(" -> ").count() as u32;
            for p in &selection.picks {
                let mut distance = steps(p);
                // A possible group of tests that holds a certain test runs it: it ranks with
                // that test.
                let held = selection
                    .picks
                    .iter()
                    .filter(|q| q.certain && !p.certain && p.covers(&q.package, &q.bin, &q.what));
                let sure = match held.map(steps).min() {
                    Some(d) => {
                        distance = distance.min(d);
                        true
                    }
                    None => false,
                };
                if distance > MAX_DISTANCE {
                    continue;
                }
                let name = p.what.text();
                let (path, line) = p.place.rsplit_once(':').unwrap_or((&p.place, "0"));
                entries.push(Entry {
                    section: if p.certain {
                        Section::Tests
                    } else {
                        Section::PossibleTests
                    },
                    distance,
                    item: name.clone(),
                    path: path.to_string(),
                    line: line.parse().unwrap_or(0),
                    text: format!(
                        "{} {} {name}  {}\n      {}",
                        p.package,
                        p.bin.text(),
                        p.place,
                        p.reason
                    ),
                    short: None,
                    sure,
                });
            }
            let listed: Vec<String> = entries
                .iter()
                .filter(|e| matches!(e.section, Section::Callers | Section::Source))
                .map(|e| e.item.clone())
                .collect();
            // A test is listed once, as a test.
            let tests: Vec<&str> = selection.picks.iter().map(|p| p.place.as_str()).collect();
            let seeds = &selection.cone.scoped.new_seeds;
            for unit in 0..reached.level.len() as u32 {
                let level = reached.level[unit as usize];
                if level == Level::No || seeds.binary_search_by_key(&unit, |x| x.unit).is_ok() {
                    continue;
                }
                let distance = depth(&reached.next, unit);
                // Possible callers spread wide; only the near ones are worth a place.
                let far = match level {
                    Level::Certain => MAX_DISTANCE,
                    _ => 2,
                };
                if !(2..=far).contains(&distance) {
                    continue;
                }
                let path = side.unit_path(unit).to_string();
                if listed.contains(&path) {
                    continue;
                }
                let place = format!("{}:{}", side.path_of(unit), side.unit_line(unit));
                if tests.contains(&place.as_str()) {
                    continue;
                }
                entries.push(Entry {
                    section: match level {
                        Level::Certain => Section::Callers,
                        _ => Section::PossibleCallers,
                    },
                    distance,
                    text: format!(
                        "{path}  ({}, {place})  -> {}",
                        side.unit(unit).kind.as_str(),
                        side.unit_path(reached.next[unit as usize])
                    ),
                    item: path,
                    path: side.path_of(unit).to_string(),
                    line: side.unit_line(unit),
                    short: None,
                    sure: false,
                });
            }
        }
        s.loads.give_back(selection);
        for f in &self.focus {
            if let Some(it) = &f.item
                && let Some(items) = crate::coverage::of_blob(s, &f.blob, &f.path)?
                && let Some((_, c)) = items.iter().find(|(i, _)| i == it)
            {
                let tests = match c.tests.is_empty() {
                    true => String::new(),
                    false => format!("; run by {}", c.tests.join(", ")),
                };
                entries.push(Entry {
                    section: Section::Coverage,
                    distance: 1,
                    item: it.qualified_name(),
                    path: f.path.clone(),
                    line: it.line,
                    text: format!(
                        "{} of {} instrumented lines run{tests}",
                        c.covered, c.instrumented
                    ),
                    short: None,
                    sure: false,
                });
            }
            if let Some(it) = &f.item
                && let Err(e) = history(s, &self.rev, &f.path, it, &mut entries)
            {
                // The history is a help, not the answer: say why it is missing.
                entries.push(Entry {
                    section: Section::History,
                    distance: 2,
                    item: it.qualified_name(),
                    path: f.path.clone(),
                    line: it.line,
                    text: format!("unavailable: {e}"),
                    short: None,
                    sure: false,
                });
            }
        }
        Ok(Gathered {
            rev: self.rev,
            targets: self.focus.len(),
            entries,
        })
    }
}

/// Steps from a unit to the change on its walk's way.
fn depth(next: &[u32], mut unit: u32) -> u32 {
    let mut n = 0;
    while let Some(&to) = next.get(unit as usize) {
        if to == u32::MAX || n > MAX_DISTANCE {
            break;
        }
        (unit, n) = (to, n + 1);
    }
    n
}

/// The id of the empty tree, in the hash of the repository's ids.
fn empty_tree(like: &str) -> &'static str {
    match like.len() {
        64 => "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321",
        _ => "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
    }
}

/// `krate::module::name  (kind, path:line)  ` and the item's signature in backquotes.
fn def_line(s: &mut Session, world: &World, id: DefId) -> io::Result<(String, String)> {
    let d = world.def(id);
    let file = &world.files()[id.file as usize];
    let name = world.facts(id.file).name(d.name);
    let signature =
        s.ix.outline_at(&file.blob, &file.path)?
            .items
            .into_iter()
            .find(|it| it.line == d.line && it.name == name)
            .map(|it| it.signature);
    let path = match world.impl_trait(id) {
        Some(t) => format!("{} (impl {t})", world.path_of(id)),
        None => world.path_of(id),
    };
    let mut text = format!("{path}  ({}, {}:{})", d.kind.as_str(), file.path, d.line);
    if let Some(sig) = signature {
        text.push_str(&format!("  `{sig}`"));
    }
    Ok((path, text))
}

/// The line of a definition.
fn d_line(world: &World, id: DefId) -> u32 {
    world.def(id).line
}

/// The repository functions that a call with no exact answer may call, at most
/// [`MAX_POSSIBLE`] of them, nearest to `from` first: those that its path names, or, for a
/// method call, the methods of its name. None when more than [`MAX_NAMED`] have the name.
fn possible_callees(world: &World, from: DefId, text: &str) -> Vec<DefId> {
    let (spec, method) = match text.strip_prefix('.') {
        Some(name) => (name, true),
        None => (text, false),
    };
    let fns = edges::find_defs(world, spec).into_iter().filter(|&t| {
        let d = world.def(t);
        d.kind == Kind::Fn && (!method || d.flags & crate::facts::METHOD != 0) && t != from
    });
    let mut fns: Vec<DefId> = fns.collect();
    if fns.len() > MAX_NAMED {
        return Vec::new();
    }
    let here = &world.files()[from.file as usize].path;
    let shared = |t: &DefId| {
        let there = &world.files()[t.file as usize].path;
        here.split('/')
            .zip(there.split('/'))
            .take_while(|(a, b)| a == b)
            .count()
    };
    fns.sort_by_key(|t| (t.file != from.file, std::cmp::Reverse(shared(t)), *t));
    fns.truncate(MAX_POSSIBLE);
    fns
}

/// How many functions [`possible_callees`] gives for a call.
const MAX_POSSIBLE: usize = 4;
/// Above this many functions of a name, a call with no exact answer gives none.
const MAX_NAMED: usize = 12;

/// What the item and the functions declared in it call and name, and what calls it: the
/// answers of `callees` and `callers`.
fn related(
    s: &mut Session,
    world: &World,
    id: DefId,
    (first, last): (u32, u32),
    entries: &mut Vec<Entry>,
) -> io::Result<()> {
    let spec = world.path_of(id);
    let push =
        |s: &mut Session, entries: &mut Vec<Entry>, section, target: DefId, extra: String| {
            let (item, text) = def_line(s, world, target)?;
            let file = &world.files()[target.file as usize];
            entries.push(Entry {
                section,
                distance: 1,
                item,
                path: file.path.clone(),
                line: world.def(target).line,
                text: text + &extra,
                short: None,
                sure: false,
            });
            io::Result::Ok(())
        };
    // The item and the functions declared in its body.
    let facts = world.facts(id.file);
    let nested = facts.defs.iter().enumerate().filter(|(i, d)| {
        *i as u32 != id.def
            && d.kind == Kind::Fn
            && (first..=last).contains(&d.line)
            && !facts.scopes[d.scope as usize].module
    });
    let mut owners: Vec<u32> = vec![id.def];
    owners.extend(nested.map(|(i, _)| i as u32));
    let mut seen: Vec<DefId> = vec![id];
    let mut unsure: Vec<(DefId, String)> = Vec::new();
    for &owner in &owners {
        let me = DefId {
            file: id.file,
            def: owner,
        };
        let calls = edges::callees(world, &world.path_of(me));
        for c in calls.iter().filter(|c| c.0 == me).flat_map(|c| &c.1) {
            match c.outcome {
                Outcome::Resolved(t) | Outcome::Dispatch(t) => {
                    if !seen.contains(&t) {
                        seen.push(t);
                        push(s, entries, Section::Callees, t, String::new())?;
                    }
                }
                Outcome::Unknown(_) => {
                    let at = format!("  {} at {}:{}", c.text, c.line, c.col + 1);
                    unsure.extend(
                        possible_callees(world, me, &c.text)
                            .into_iter()
                            .map(|t| (t, at.clone())),
                    );
                }
                _ => {}
            }
        }
    }
    // The types that the item names, and the functions that it names as values: `map(f)`.
    let (mut types, mut values) = (Vec::new(), Vec::new());
    edges::occurrences(world, id.file..id.file + 1, None, |o| {
        let named = owners.contains(&o.owner) && o.last && o.kind != OccKind::Site(SiteKind::Call);
        let Outcome::Resolved(t) = o.outcome else {
            return;
        };
        match world.def(t).kind {
            Kind::Fn if named && o.kind == OccKind::Site(SiteKind::Value) => values.push(t),
            Kind::Fn | Kind::Mod | Kind::Field | Kind::Variant => {}
            _ if named => types.push(t),
            _ => {}
        }
    });
    let values = values.into_iter().map(|t| (t, "  as a value".to_string()));
    let types = types.into_iter().map(|t| (t, String::new()));
    for (section, list) in [
        (Section::Callees, values.collect::<Vec<_>>()),
        (Section::Types, types.collect()),
    ] {
        for (t, extra) in list {
            if !seen.contains(&t) {
                seen.push(t);
                push(s, entries, section, t, extra)?;
            }
        }
    }
    // A call with no exact answer: the few functions that it may call, after the certain
    // ones.
    for (t, at) in unsure {
        if !seen.contains(&t) {
            seen.push(t);
            push(s, entries, Section::PossibleCallees, t, at)?;
        }
    }
    let refs = edges::refs(world, &spec, true);
    // Each caller with its calls, and the places where it names the item as a value, which
    // `refs` lists as not called: the caller depends on the item all the same.
    let mut by_owner: Vec<(u32, u32, [Vec<String>; 2])> = Vec::new();
    let calls = refs.targets.iter().filter(|t| t.0 == id).flat_map(|t| &t.1);
    let values = refs.unknown.iter().filter(|u| u.1 == Reason::NotCalled);
    let sites = calls
        .map(|(at, _)| (at, 0))
        .chain(values.map(|(at, _)| (at, 1)));
    for (at, how) in sites {
        let place = format!("{}:{}", at.line, at.col + 1);
        match by_owner
            .iter_mut()
            .find(|o| (o.0, o.1) == (at.file, at.owner))
        {
            Some(o) => o.2[how].push(place),
            None => {
                let mut places = [Vec::new(), Vec::new()];
                places[how].push(place);
                by_owner.push((at.file, at.owner, places));
            }
        }
    }
    for (file, owner, [calls, values]) in by_owner {
        let mut text = String::new();
        if !calls.is_empty() {
            text += &format!("  calls at {}", calls.join(", "));
        }
        if !values.is_empty() {
            text += &format!("  names it as a value at {}", values.join(", "));
        }
        let calls = text;
        match owner {
            u32::MAX => {
                let path = &world.files()[file as usize].path;
                entries.push(Entry {
                    section: Section::Callers,
                    distance: 1,
                    item: path.clone(),
                    path: path.clone(),
                    line: 0,
                    text: format!("{path}{calls}"),
                    short: None,
                    sure: false,
                });
            }
            def => push(s, entries, Section::Callers, DefId { file, def }, calls)?,
        }
    }
    for (at, reason) in refs.unknown.iter().filter(|u| u.1 != Reason::NotCalled) {
        let path = &world.files()[at.file as usize].path;
        let from = match at.owner {
            u32::MAX => String::new(),
            def => format!("  in {}", world.path_of(DefId { file: at.file, def })),
        };
        entries.push(Entry {
            section: Section::PossibleCallers,
            distance: 1,
            item: path.clone(),
            path: path.clone(),
            line: at.line,
            text: format!(
                "{path}:{}:{}  {}{from}",
                at.line,
                at.col + 1,
                reason.as_str()
            ),
            short: None,
            sure: false,
        });
    }
    Ok(())
}

/// The latest commits of the item's file that changed the item: an item-diff of each.
fn history(
    s: &mut Session,
    rev: &str,
    path: &str,
    it: &Item,
    entries: &mut Vec<Entry>,
) -> io::Result<()> {
    let commit = s.ix.source.resolve_commit(rev)?;
    let found = crate::history::walk(s, &commit, path, it, usize::MAX, HISTORY)?;
    for step in &found.steps {
        entries.push(Entry {
            section: Section::History,
            // The newest change first, after the direct callers and callees, as far as its
            // commit is down the file's log.
            distance: 2 + step.file_commit as u32,
            item: it.qualified_name(),
            path: path.to_string(),
            line: it.line,
            text: format!(
                "{} {} [{}] {}",
                &step.commit[..10],
                step.date,
                step.how.text(),
                step.subject
            ),
            short: None,
            sure: false,
        });
    }
    if let Some(why) = found.stopped {
        return Err(io::Error::new(io::ErrorKind::NotFound, why));
    }
    Ok(())
}

/// A context cut to its budget.
pub struct Packed {
    pub part: Part,
    pub budget: usize,
    pub targets: usize,
    pub rev: String,
    /// The entries kept, in rank order, with the shorter text where the whole did not fit.
    pub kept: Vec<Entry>,
    /// The entries left out, in rank order.
    pub left: Vec<Entry>,
    /// For the brief, the entries that only a part gives, whole: what the last line counts.
    pub aside: Vec<Entry>,
}

impl Gathered {
    /// The entries of a part, cut to `budget`. The brief keeps the target's signature, the
    /// first direct callers and callees and the first test names, one line each, and sets
    /// the rest aside; a part keeps its sections whole; `all` keeps every section.
    pub fn view(mut self, part: Part, budget: usize) -> Packed {
        self.entries.sort_by_key(|e| e.rank());
        let mut aside = Vec::new();
        match part {
            Part::All => {}
            Part::Brief => {
                let mut listed: Vec<(Section, usize)> = Vec::new();
                let mut keep = Vec::new();
                for e in std::mem::take(&mut self.entries) {
                    let n = match listed.iter_mut().find(|l| l.0 == e.section) {
                        Some(l) => &mut l.1,
                        None => {
                            listed.push((e.section, 0));
                            &mut listed.last_mut().expect("pushed").1
                        }
                    };
                    if *n >= Part::brief_room(&e) {
                        aside.push(e);
                        continue;
                    }
                    *n += 1;
                    let first = e.text.lines().next().unwrap_or("").to_string();
                    let line = match e.section {
                        // The signature; the source itself is a part.
                        Section::Source => e.short.clone().unwrap_or(first),
                        _ => first,
                    };
                    if e.section == Section::Source {
                        aside.push(e.clone());
                    }
                    keep.push(Entry {
                        text: line,
                        short: None,
                        ..e
                    });
                }
                self.entries = keep;
            }
            p => self.entries.retain(|e| Part::of(e.section) == p),
        }
        self.pack(part, aside, budget)
    }

    /// Keeps entries in rank order while they fit, a shorter text if only that fits, and
    /// leaves out the rest. The printed answer, headings included, fits the budget.
    fn pack(self, part: Part, aside: Vec<Entry>, budget: usize) -> Packed {
        let mut packed = Packed {
            part,
            budget,
            targets: self.targets,
            rev: self.rev,
            kept: Vec::new(),
            left: Vec::new(),
            aside,
        };
        let mut used = tokens(packed.frame("").as_bytes());
        for mut e in self.entries {
            let cost = |t: &str| tokens(t.as_bytes()) + 1;
            if used + cost(&e.text) + 40 <= budget {
                used += cost(&e.text);
                packed.kept.push(e);
            } else if let Some(short) = e.short.take().filter(|t| used + cost(t) + 40 <= budget) {
                used += cost(&short);
                e.text = short;
                packed.kept.push(e);
            } else {
                packed.left.push(e);
            }
        }
        // Headings and the summary lines: drop the last kept entries until all fits.
        while packed.text_len() > budget && !packed.kept.is_empty() {
            let e = packed.kept.pop().expect("not empty");
            packed.left.insert(0, e);
        }
        packed
    }
}

impl Packed {
    /// The first line, with `rest` after the counts.
    fn frame(&self, rest: &str) -> String {
        let n = |v: &[&Entry]| v.iter().map(|e| tokens(e.text.as_bytes())).sum::<usize>();
        let part = match self.part {
            Part::All => String::new(),
            p => format!(" {}", p.as_str()),
        };
        let left = self.left_out();
        format!(
            "# context {}{part}: {} targets, {} entries ({} tokens) in a budget of {}; left out {} entries ({} tokens){rest}\n",
            self.rev,
            self.targets,
            self.kept.len(),
            n(&self.kept.iter().collect::<Vec<_>>()),
            self.budget,
            left.len(),
            n(&left),
        )
    }

    /// The entries the answer does not hold: those the budget left out, and for the brief
    /// those set aside. A source that the brief cut to its signature counts once.
    fn left_out(&self) -> Vec<&Entry> {
        let cut = self
            .left
            .iter()
            .filter(|e| !(self.part == Part::Brief && e.section == Section::Source));
        cut.chain(&self.aside).collect()
    }

    fn text_len(&self) -> usize {
        let mut out = Vec::new();
        let _ = self.write_text(&mut out, "");
        tokens(&out)
    }

    /// The left-out entries, counted by section.
    fn left_by_section(&self) -> Vec<(Section, usize)> {
        count_by(self.left_out(), |e| e.section)
    }

    pub fn write_text(&self, out: &mut impl Write, _target: &str) -> io::Result<()> {
        out.write_all(self.frame("").as_bytes())?;
        let mut sections: Vec<&Entry> = self.kept.iter().collect();
        sections.sort_by_key(|e| e.section);
        for run in sections.chunk_by(|a, b| a.section == b.section) {
            if run[0].section == Section::Source {
                for e in run {
                    writeln!(out, "## {}  {}:{}", e.item, e.path, e.line)?;
                    writeln!(out, "{}", e.text.trim_end())?;
                }
                continue;
            }
            writeln!(out, "## {}", run[0].section.as_str())?;
            for e in run {
                writeln!(out, "  {}", e.text)?;
            }
        }
        if self.part == Part::Brief {
            let more = count_by(self.left_out(), |e| Part::of(e.section));
            let parts: Vec<String> = more
                .iter()
                .map(|(p, n)| format!("{} {n}", p.as_str()))
                .collect();
            if !parts.is_empty() {
                writeln!(
                    out,
                    "# more: {}; ask for a part with `part` (CLI `--part`): {}",
                    parts.join(", "),
                    Part::NAMES
                )?;
            }
            return Ok(());
        }
        let left = self.left_by_section();
        if !left.is_empty() {
            let parts: Vec<String> = left
                .iter()
                .map(|(s, n)| format!("{n} {}", s.as_str()))
                .collect();
            writeln!(
                out,
                "# left out: {}; raise the budget for them",
                parts.join(", ")
            )?;
        }
        Ok(())
    }

    pub fn write_json(&self, out: &mut impl Write, target: &str) -> io::Result<()> {
        let entry = |e: &Entry| {
            format!(
                "{{\"section\":\"{}\",\"distance\":{},\"item\":{},\"path\":{},\"line\":{},\"tokens\":{},\"text\":{}}}",
                e.section.as_str(),
                e.distance,
                js(&e.item),
                js(&e.path),
                e.line,
                tokens(e.text.as_bytes()),
                js(&e.text)
            )
        };
        let kept: Vec<String> = self.kept.iter().map(entry).collect();
        let left: Vec<String> = self
            .left_by_section()
            .iter()
            .map(|(s, n)| format!("{}:{n}", js(s.as_str())))
            .collect();
        let left_out = self.left_out();
        writeln!(
            out,
            "{{\"version\":{},\"command\":\"context\",\"rev\":{},\"target\":{},\"part\":\"{}\",\"budget\":{},\"tokens\":{},\"entries\":[{}],\"left_out\":{{\"entries\":{},\"tokens\":{},\"sections\":{{{}}}}}}}",
            crate::cli::JSON_VERSION,
            js(&self.rev),
            js(target),
            self.part.as_str(),
            self.budget,
            self.text_len(),
            kept.join(","),
            left_out.len(),
            left_out
                .iter()
                .map(|e| tokens(e.text.as_bytes()))
                .sum::<usize>(),
            left.join(",")
        )
    }
}

/// Entries counted by a key, in key order.
fn count_by<K: Ord + Copy>(entries: Vec<&Entry>, key: impl Fn(&Entry) -> K) -> Vec<(K, usize)> {
    let mut by: Vec<(K, usize)> = Vec::new();
    for e in entries {
        let k = key(e);
        match by.iter_mut().find(|b| b.0 == k) {
            Some(b) => b.1 += 1,
            None => by.push((k, 1)),
        }
    }
    by.sort();
    by
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets() {
        assert_eq!(Target::parse("a..b"), Target::Range("a".into(), "b".into()));
        assert_eq!(
            Target::parse("src/a.rs:12"),
            Target::Line("src/a.rs".into(), 12)
        );
        assert_eq!(Target::parse("k::run"), Target::Item("k::run".into()));
        assert_eq!(Target::parse("a...b"), Target::Item("a...b".into()));
        assert_eq!(line_span(b"a\nbc\n", 2), Some((2, 4)));
        assert_eq!(line_span(b"a\nbc", 3), None);
    }
}
