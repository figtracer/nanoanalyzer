//! Expands the calls of `macro_rules!` of the repository whose macro rustc's textual scope
//! gives for certain, so that the items, modules, imports, impls and calls that they write are
//! facts and API rows like written ones.
//!
//! A round has three steps. [`Laid::decide`] walks each crate in text order, as rustc's
//! textual scope does: a `macro_rules!` is in scope after it in its module and the modules in
//! it, a `#[macro_use]` module keeps its macros in scope after it, and a call takes the last
//! one of its name. Then each file with calls to expand gets a new text with each call
//! replaced by [`MacroRules::expand_code`], with [`Origins`] that give every token from the file
//! its place there; in it, the calls that the macro writes of itself expand too, as a macro
//! that munches its tokens one rule at a time does. Its facts are read from that text. The
//! module tree is laid again, and the next round expands the calls that the expansions wrote.
//! After the last round, the API surface of each expanded file is read from its text.
//!
//! A call does not expand, and stays as before, where the macro is not certain (a module whose
//! macros cannot be read, a `cfg` on the last of two definitions), where the expander declines,
//! or where the expansion does not parse in place. Nor where a name in the call's tokens may
//! meet a local of the macro: rustc keeps those apart (hygiene) and the text does not.
//!
//! The facts of an expanded file are stored by a key of the file's blob and the calls that
//! expanded in it, round by round, and its surface by the key of its last round. A warm run
//! reads them; a run that misses one reads every text again.

use std::{collections::BTreeMap, io};

use ra_ap_syntax::{
    AstNode, SourceFile, SyntaxKind, SyntaxNode, TextRange,
    ast::{self, HasName},
};

use crate::{
    api,
    expand::{Code, MacroRules},
    facts::{self, CFG, CallKind, Facts, MarkKind, NONE, Origins},
    nesting::{MAX_NESTING, nesting},
    outline::{EDITION, MacroUse, checked_text, line_starts, on_parse_stacks},
    resolve::Laid,
    source::ObjectSource,
    store::Space,
    symtree::{Index, hex},
};

/// Rounds of expansion: calls that expansions write, nested this deep.
const MAX_ROUNDS: u32 = 8;
/// How deep a macro's calls of itself are expanded in its expansion; rustc's recursion limit
/// is 128 for the whole chain.
const MAX_DEPTH: u32 = 64;

/// Whether a revision's world expands the calls of the repository's `macro_rules!`: the
/// `--macros` switch of the CLI and the `macros` argument of the MCP tools. Off by default:
/// expansion parses each file with expanded calls again, round by round. The records of an
/// expanded file have keys of their own, so a world built one way never reads the other's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Macros {
    #[default]
    Off,
    On,
}

/// A call to expand: the file and [`Mark`] of the call, and of the `macro_rules!`; and the
/// [`Decided::scopes`] entry of the other macros that a call written by its expansion names
/// for certain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Decision {
    pub file: u32,
    pub call: u32,
    pub def_file: u32,
    pub def: u32,
    pub scope: u32,
}

/// The calls of a round, by file, and the scopes that they name, each a sorted list of the
/// `(file, mark)` of `macro_rules!`, one per name.
#[derive(Default)]
struct Decided {
    calls: Vec<Decision>,
    scopes: Vec<Vec<(u32, u32)>>,
}

/// A file whose calls were expanded, and the key of its facts and surface in the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expanded {
    pub file: u32,
    pub key: String,
}

/// A `macro_rules!` in textual scope, or, with no `mark`, a module whose macros are not known
/// (any name).
#[derive(Clone, Copy, Debug)]
struct Entry<'a> {
    name: &'a str,
    /// The file and scope where it is in scope; another file's are in scope everywhere in this
    /// one.
    file: u32,
    scope: u32,
    /// The definition: its file and mark.
    def_file: u32,
    mark: u32,
    cfg: bool,
}

/// Whether `scope` is `outer` or inside it.
fn within(facts: &Facts, mut scope: u32, outer: u32) -> bool {
    loop {
        if scope == outer {
            return true;
        }
        match facts.scopes.get(scope as usize) {
            Some(s) if s.parent != NONE => scope = s.parent,
            _ => return false,
        }
    }
}

/// The walk of one crate in text order.
struct Walk<'a> {
    laid: &'a Laid,
    krate: u32,
    /// For each file walked, the calls that it decided.
    out: Vec<(u32, Vec<Decision>)>,
    /// The scopes of all walks, each once, with its index.
    scopes: &'a mut BTreeMap<Vec<(u32, u32)>, u32>,
}

impl<'a> Walk<'a> {
    fn visible(&self, e: &Entry, file: u32, scope: u32) -> bool {
        e.file != file || within(self.laid.loaded.facts(file), scope, e.scope)
    }

    /// Walks the file of `module` with `stack` in scope at its `mod` item. Returns the macros
    /// that it leaves in scope at its end.
    fn file(&mut self, module: u32, mut stack: Vec<Entry<'a>>) -> Vec<Entry<'a>> {
        let laid = self.laid;
        let file = laid.modules[module as usize].file;
        let facts = laid.loaded.facts(file);
        let first = stack.len();
        let mut decided = Vec::new();
        for (i, mark) in facts.marks.iter().enumerate() {
            let i = i as u32;
            match mark.kind {
                MarkKind::Rules => {
                    let d = &facts.defs[mark.item as usize];
                    stack.push(Entry {
                        name: facts.name(d.name),
                        file,
                        scope: mark.scope,
                        def_file: file,
                        mark: i,
                        cfg: d.flags & CFG != 0,
                    });
                }
                // The file's own `#![macro_use]`: its parent reads it.
                MarkKind::Mod(_) if mark.item == NONE => {}
                MarkKind::Mod(used) => {
                    let d = &facts.defs[mark.item as usize];
                    let cfg = d.flags & CFG != 0;
                    if d.link != NONE {
                        // The end of an inline module: its macros leave scope.
                        let mut k = stack.len();
                        while k > first
                            && stack[k - 1].file == file
                            && within(facts, stack[k - 1].scope, d.link)
                        {
                            k -= 1;
                        }
                        let inner: Vec<Entry> = stack.drain(k..).collect();
                        let top = inner.into_iter().filter(|e| e.scope == d.link);
                        promote(&mut stack, top, used, cfg, file, mark.scope);
                        continue;
                    }
                    let child = laid.module_at(file, facts.module_of(mark.scope), self.krate);
                    let child = child.and_then(|m| laid.child_of(m, file, mark.item));
                    let Some(child) = child else {
                        // A module that is not read may define any macro.
                        let used = match used {
                            MacroUse::No => MacroUse::No,
                            _ => MacroUse::Maybe,
                        };
                        promote(&mut stack, std::iter::empty(), used, cfg, file, mark.scope);
                        continue;
                    };
                    let view: Vec<Entry> = (stack.iter())
                        .filter(|e| self.visible(e, file, mark.scope))
                        .copied()
                        .collect();
                    let child_file = laid.modules[child as usize].file;
                    let own =
                        laid.loaded
                            .facts(child_file)
                            .marks
                            .first()
                            .and_then(|m| match m.kind {
                                MarkKind::Mod(u) if m.item == NONE => Some(u),
                                _ => None,
                            });
                    let left = self.file(child, view);
                    let used = match (used, own) {
                        (MacroUse::Yes, _) | (_, Some(MacroUse::Yes)) => MacroUse::Yes,
                        (MacroUse::Maybe, _) | (_, Some(MacroUse::Maybe)) => MacroUse::Maybe,
                        _ => MacroUse::No,
                    };
                    promote(&mut stack, left.into_iter(), used, cfg, file, mark.scope);
                }
                MarkKind::Call(_) => {
                    let name = facts.name(mark.item);
                    if let Some((def_file, def)) = self.lookup(&stack, file, mark.scope, name) {
                        let scope = self.scope(&stack, file, mark.scope);
                        decided.push(Decision {
                            file,
                            call: i,
                            def_file,
                            def,
                            scope,
                        });
                    }
                }
            }
        }
        self.out.push((file, decided));
        let left = stack.drain(first..);
        left.filter(|e| e.file == file && e.scope == 0).collect()
    }

    /// The `macro_rules!` that a call names for certain: the last one of its name in scope,
    /// unless a module with unknown macros comes after it, or it has a `cfg` and another one
    /// is in scope before it.
    fn lookup(&self, stack: &[Entry], file: u32, scope: u32, name: &str) -> Option<(u32, u32)> {
        // rustc compares names in Unicode normal form C: two names that are not ASCII may be
        // one.
        let may_be =
            |e: &Entry| e.mark == NONE || e.name == name || !(e.name.is_ascii() && name.is_ascii());
        let mut found = stack
            .iter()
            .rev()
            .filter(|e| self.visible(e, file, scope) && may_be(e));
        let last = found.next()?;
        if last.mark == NONE || last.name != name || (last.cfg && found.next().is_some()) {
            return None;
        }
        Some((last.def_file, last.mark))
    }
}

impl Walk<'_> {
    /// The index of the scope at `scope` of `file`: each name in scope with the macro that it
    /// names for certain there.
    fn scope(&mut self, stack: &[Entry], file: u32, scope: u32) -> u32 {
        let mut names: Vec<&str> = (stack.iter())
            .filter(|e| e.mark != NONE && self.visible(e, file, scope))
            .map(|e| e.name)
            .collect();
        names.sort_unstable();
        names.dedup();
        let mut defs: Vec<(u32, u32)> = (names.into_iter())
            .filter_map(|n| self.lookup(stack, file, scope, n))
            .collect();
        defs.sort_unstable();
        let next = self.scopes.len() as u32;
        *self.scopes.entry(defs).or_insert(next)
    }
}

/// Puts the macros that a module leaves in scope at its end into the scope of its `mod` item:
/// all of them with `#[macro_use]`, unknown ones where an attribute may be `macro_use`.
fn promote<'a>(
    stack: &mut Vec<Entry<'a>>,
    left: impl Iterator<Item = Entry<'a>>,
    used: MacroUse,
    cfg: bool,
    file: u32,
    scope: u32,
) {
    match used {
        MacroUse::No => {}
        MacroUse::Yes => stack.extend(left.map(|e| Entry {
            file,
            scope,
            cfg: e.cfg || cfg,
            ..e
        })),
        MacroUse::Maybe => stack.push(Entry {
            name: "",
            file,
            scope,
            def_file: NONE,
            mark: NONE,
            cfg,
        }),
    }
}

impl Laid {
    /// The module of the crate `krate` at `(file, scope)`, if it is laid.
    fn module_at(&self, file: u32, scope: u32, krate: u32) -> Option<u32> {
        let place = |m: u32| {
            let m = &self.modules[m as usize];
            (m.file, m.scope, m.krate)
        };
        let i = self
            .by_place
            .binary_search_by(|&m| place(m).cmp(&(file, scope, krate)))
            .ok()?;
        Some(self.by_place[i])
    }

    /// The module that the `mod` item `def` of `file` declares in module `m`.
    fn child_of(&self, m: u32, file: u32, def: u32) -> Option<u32> {
        let decl = crate::resolve::DefId { file, def };
        let i = (self.children)
            .binary_search_by(|c| (c.0, c.1).cmp(&(m, decl)))
            .ok()?;
        Some(self.children[i].2)
    }

    /// The calls to expand, by file. A file that two crates walk with other answers expands
    /// none.
    fn decide(&self) -> Decided {
        let mut walked = Vec::new();
        let mut scopes = BTreeMap::new();
        for krate in 0..self.roots.len() as u32 {
            let root = self.roots[krate as usize];
            if root == NONE || self.loaded.layout.crates[krate as usize].legacy {
                continue;
            }
            let mut walk = Walk {
                laid: self,
                krate,
                out: Vec::new(),
                scopes: &mut scopes,
            };
            walk.file(root, Vec::new());
            walked.extend(walk.out);
        }
        walked.sort();
        let mut walks = vec![Vec::new(); scopes.len()];
        for (defs, i) in scopes {
            walks[i as usize] = defs;
        }
        // The macros that a call written by an expansion names, where each crate names the
        // same one.
        let mut scopes = BTreeMap::new();
        let mut calls = Vec::new();
        let target = |d: &Decision| (d.call, d.def_file, d.def);
        for same in walked.chunk_by(|a, b| a.0 == b.0) {
            let first = &same[0].1;
            let agree =
                |w: &(u32, Vec<Decision>)| w.1.iter().map(target).eq(first.iter().map(target));
            if !same.iter().all(agree) {
                continue;
            }
            for (i, d) in first.iter().enumerate() {
                let mut scope = walks[d.scope as usize].clone();
                for w in &same[1..] {
                    let other = &walks[w.1[i].scope as usize];
                    scope.retain(|s| other.binary_search(s).is_ok());
                }
                let next = scopes.len() as u32;
                let scope = *scopes.entry(scope).or_insert(next);
                calls.push(Decision { scope, ..*d });
            }
        }
        let mut by_index = vec![Vec::new(); scopes.len()];
        for (defs, i) in scopes {
            by_index[i as usize] = defs;
        }
        Decided {
            calls,
            scopes: by_index,
        }
    }

    /// Expands, round by round, the calls that [`Laid::decide`] gives, and lays the module
    /// tree again after each round.
    pub fn expand<S: ObjectSource>(self, ix: &mut Index<S>) -> io::Result<Laid> {
        let base = (self.loaded.by_blob.len(), self.loaded.blob_of.clone());
        match self.rounds(ix, None)? {
            Ok(laid) => Ok(laid),
            Err(mut laid) => {
                // A record is missing: read every text.
                laid.loaded.by_blob.truncate(base.0);
                laid.loaded.blob_of = base.1;
                laid.loaded.expanded.clear();
                let texts = vec![None; laid.loaded.files.len()];
                match laid.loaded.lay().rounds(ix, Some(texts))? {
                    Ok(laid) | Err(laid) => Ok(laid),
                }
            }
        }
    }

    /// The rounds of [`Laid::expand`]. Without `texts`, reads only stored records, and gives
    /// `Err` at the first that is missing.
    fn rounds<S: ObjectSource>(
        mut self,
        ix: &mut Index<S>,
        mut texts: Option<Vec<Option<Text>>>,
    ) -> io::Result<Result<Laid, Laid>> {
        let mut keys: Vec<String> = self.loaded.files.iter().map(|f| f.blob.clone()).collect();
        for _ in 0..MAX_ROUNDS {
            let Decided {
                calls: decided,
                scopes,
            } = self.decide();
            if decided.is_empty() {
                break;
            }
            let mut jobs: Vec<(u32, String, &[Decision])> = Vec::new();
            for calls in decided.chunk_by(|a, b| a.file == b.file) {
                let file = calls[0].file;
                let mut h = blake3::Hasher::new();
                h.update(b"nanoanalyzer macros 2\0");
                h.update(keys[file as usize].as_bytes());
                let def = |h: &mut blake3::Hasher, (file, def): (u32, u32)| {
                    h.update(keys[file as usize].as_bytes());
                    h.update(
                        &self.loaded.facts(file).marks[def as usize]
                            .start
                            .to_le_bytes(),
                    );
                };
                for d in calls {
                    let facts = self.loaded.facts(file);
                    h.update(&facts.marks[d.call as usize].start.to_le_bytes());
                    def(&mut h, (d.def_file, d.def));
                    let scope = &scopes[d.scope as usize];
                    h.update(&(scope.len() as u32).to_le_bytes());
                    for &s in scope {
                        def(&mut h, s);
                    }
                }
                jobs.push((file, hex(h.finalize().as_bytes()), calls));
            }
            let mut read: Vec<(u32, &String, Facts)> = Vec::with_capacity(jobs.len());
            match texts.as_mut() {
                None => {
                    for (file, key, _) in &jobs {
                        match ix.store.get(Space::MacroFacts, key)? {
                            Some(b) => {
                                ix.macro_stats.read += 1;
                                read.push((*file, key, Facts::decode(&b)?))
                            }
                            None => return Ok(Err(self)),
                        }
                    }
                }
                Some(texts) => {
                    let need: Vec<u32> = (jobs.iter())
                        .flat_map(|(file, _, calls)| {
                            let scoped = calls.iter().flat_map(|d| &scopes[d.scope as usize]);
                            (std::iter::once(*file).chain(calls.iter().map(|d| d.def_file)))
                                .chain(scoped.map(|s| s.0))
                        })
                        .collect();
                    self.load(ix, texts, &need)?;
                    // The calls expand apart, a few at a time, so that a file with many
                    // calls spreads over the threads; then each file is read again.
                    let units: Vec<&[Decision]> = (jobs.iter())
                        .flat_map(|(_, _, calls)| calls.chunks(CALLS_PER_UNIT))
                        .collect();
                    let mut units = on_parse_stacks(&units, |calls| {
                        expand_calls(&self, texts, &scopes, calls)
                    })?
                    .into_iter();
                    let pieces: Vec<Vec<Expansion>> = (jobs.iter())
                        .map(|(_, _, calls)| {
                            let n = calls.len().div_ceil(CALLS_PER_UNIT);
                            units.by_ref().take(n).flatten().collect()
                        })
                        .collect();
                    let jobs_pieces: Vec<(u32, Vec<Expansion>)> =
                        jobs.iter().map(|j| j.0).zip(pieces).collect();
                    let done = on_parse_stacks(&jobs_pieces, |(file, pieces)| {
                        splice(&self, texts, *file, pieces)
                    })?;
                    for ((file, key, _), (done, work)) in jobs.iter().zip(done) {
                        let stats = &mut ix.macro_stats;
                        stats.parsed += work.parsed;
                        stats.calls += work.calls;
                        let Some((text, facts)) = done else {
                            continue;
                        };
                        let bytes = facts.encode();
                        stats.files += 1;
                        stats.written += 1;
                        stats.written_bytes += bytes.len() as u64;
                        ix.store.put(Space::MacroFacts, key, &bytes)?;
                        texts[*file as usize] = Some(text);
                        read.push((*file, key, facts));
                    }
                }
            }
            ix.macro_stats.rounds += 1;
            for (file, key, facts) in read {
                let loaded = &mut self.loaded;
                keys[file as usize] = key.clone();
                match loaded.expanded.binary_search_by_key(&file, |e| e.file) {
                    // The file's facts of the round before are its own: they go.
                    Ok(i) => {
                        loaded.by_blob[loaded.blob_of[file as usize] as usize] = facts;
                        loaded.expanded[i].key = key.clone();
                    }
                    Err(i) => {
                        loaded.blob_of[file as usize] = loaded.by_blob.len() as u32;
                        loaded.by_blob.push(facts);
                        loaded.expanded.insert(
                            i,
                            Expanded {
                                file,
                                key: key.clone(),
                            },
                        )
                    }
                }
            }
            self = self.loaded.lay();
        }
        // The surface of each file as its last round left it.
        let expanded = &self.loaded.expanded;
        match texts {
            None if expanded.iter().all(|e| ix.store.exists(Space::Api, &e.key)) => {}
            None => return Ok(Err(self)),
            Some(texts) => {
                ix.macro_stats.parsed += (expanded.iter())
                    .map(|e| {
                        texts[e.file as usize]
                            .as_ref()
                            .map_or(0, |t| t.text.len() as u64)
                    })
                    .sum::<u64>();
                let surfaces = on_parse_stacks(expanded, |e| {
                    let text = texts[e.file as usize].as_ref().expect("an expanded text");
                    let origins = text.origins.as_ref().expect("built");
                    let tree = SourceFile::parse(&text.text, EDITION).tree();
                    api::of_expanded(&tree, origins, &text.lines)
                })?;
                for (e, surface) in expanded.iter().zip(surfaces) {
                    let bytes = surface.encode();
                    ix.macro_stats.written += 1;
                    ix.macro_stats.written_bytes += bytes.len() as u64;
                    ix.store.put(Space::Api, &e.key, &bytes)?;
                }
            }
        }
        Ok(Ok(self))
    }

    /// Reads the texts of `files` that are not read yet.
    fn load<S: ObjectSource>(
        &self,
        ix: &mut Index<S>,
        texts: &mut [Option<Text>],
        files: &[u32],
    ) -> io::Result<()> {
        let missing = |f: &&u32| texts[**f as usize].is_none();
        let blobs: Vec<String> = (files.iter().filter(missing))
            .map(|&f| self.loaded.files[f as usize].blob.clone())
            .collect();
        ix.prefetch_blobs(&blobs)?;
        for &f in files {
            if texts[f as usize].is_some() {
                continue;
            }
            let bytes = ix.source.blob(&self.loaded.files[f as usize].blob)?;
            // A file that cannot be parsed has no facts to expand in.
            let Ok(text) = checked_text(&bytes) else {
                continue;
            };
            texts[f as usize] = Some(Text {
                lines: line_starts(&text),
                text: text.into_owned(),
                origins: None,
            });
        }
        Ok(())
    }
}

/// The text of a file as its facts were read: the file's own, or one with calls expanded.
#[derive(Clone, Debug)]
pub struct Text {
    text: String,
    origins: Option<Origins>,
    /// The line starts of the file's own text.
    lines: Vec<u32>,
}

/// The node of kind `kind` at exactly `range`.
fn node_at(root: &SyntaxNode, start: u32, end: u32, kind: SyntaxKind) -> Option<SyntaxNode> {
    let range = TextRange::new(start.into(), end.into());
    if range.end() > root.text_range().end() {
        return None;
    }
    let el = root.covering_element(range);
    let node = el.as_node().cloned().or_else(|| el.parent())?;
    node.ancestors()
        .find(|n| n.kind() == kind && n.text_range() == range)
}

/// The text that replaces a call: its expansion, in parentheses in an expression. `origins`
/// as in [`Code`], with offsets in `text`.
#[derive(Clone)]
struct Piece {
    start: u32,
    end: u32,
    text: String,
    origins: Vec<(u32, u32, u32)>,
}

impl Piece {
    fn new(start: u32, end: u32, code: Code, kind: CallKind) -> Piece {
        match kind {
            CallKind::Expr => Piece {
                start,
                end,
                text: format!("({})", code.text),
                origins: (code.origins.iter())
                    .map(|&(off, at, len)| (off + 1, at, len))
                    .collect(),
            },
            CallKind::Items | CallKind::Stmt => Piece {
                start,
                end,
                text: code.text,
                origins: code.origins,
            },
        }
    }
}

/// The text of `host` with each piece in place of its call, and the origins of its tokens.
fn build(host: &Text, pieces: &[Piece]) -> Text {
    let mut text = String::with_capacity(host.text.len());
    let mut runs: Vec<(u32, u32, u32)> = Vec::new();
    // The host's bytes `from..to`, put at the end of `text`.
    let copy = |text: &mut String, runs: &mut Vec<(u32, u32, u32)>, from: u32, to: u32| {
        let base = text.len() as u32;
        match &host.origins {
            None if from < to => runs.push((base, to - from, from)),
            None => {}
            Some(o) => {
                let first = o.runs.partition_point(|r| r.0 + r.1 <= from);
                for &(s, l, f) in o.runs[first..].iter().take_while(|r| r.0 < to) {
                    let (a, b) = (s.max(from), (s + l).min(to));
                    if a < b {
                        runs.push((base + a - from, b - a, f + a - s));
                    }
                }
            }
        }
        text.push_str(&host.text[from as usize..to as usize]);
    };
    let mut at = 0;
    for p in pieces {
        copy(&mut text, &mut runs, at, p.start);
        let base = text.len() as u32;
        for &(off, src, len) in &p.origins {
            let from = match &host.origins {
                None => Some(src),
                Some(o) => o.map(src),
            };
            if let Some(from) = from {
                runs.push((base + off, len, from));
            }
        }
        text.push_str(&p.text);
        at = p.end;
    }
    copy(&mut text, &mut runs, at, host.text.len() as u32);
    Text {
        text,
        origins: Some(Origins { runs }),
        lines: host.lines.clone(),
    }
}

/// Where an offset of the host outside every piece is in the built text.
fn moved(pieces: &[Piece], at: u32) -> u32 {
    let grown: i64 = (pieces.iter().filter(|p| p.end <= at))
        .map(|p| p.text.len() as i64 - i64::from(p.end - p.start))
        .sum();
    (i64::from(at) + grown) as u32
}

/// The text of an expansion in a file where its kind of call parses, and the length of what
/// comes before it.
fn in_context(code: &Code, kind: CallKind) -> (String, u32) {
    let (head, tail) = match kind {
        CallKind::Items => ("", ""),
        CallKind::Stmt => ("fn f(){", "\n}"),
        CallKind::Expr => ("fn f(){(", "\n);}"),
    };
    (format!("{head}{}{tail}", code.text), head.len() as u32)
}

/// `code`, an expansion of the macro `name` by `rules`, as it goes in place of its call: its
/// calls of `name` expanded by [`inner`], checked by [`fits`], then the calls that it writes of
/// the other macros of `table` expanded the same way by [`nest`]. `None` if it does not fit.
fn finish(
    table: &[&Named],
    (name, rules): &Named,
    code: Code,
    kind: CallKind,
    depth: u32,
    parsed: &mut u64,
) -> Option<Code> {
    let code = inner(rules, name, code, kind, depth, parsed);
    fits(&code, kind, parsed)?;
    Some(nest(table, code, kind, depth, parsed))
}

/// `code` with the calls in it of the macros of `table` expanded by [`finish`], as the next
/// round would expand them: their textual scope is that of the call that wrote `code`, unless
/// `code` defines a macro or has a module or an `extern crate`, which may bring macros. A call
/// that does not expand stays, for the next round.
fn nest(table: &[&Named], code: Code, kind: CallKind, depth: u32, parsed: &mut u64) -> Code {
    if depth >= MAX_DEPTH || !table.iter().any(|n| may_call(&code.text, &n.0)) {
        return code;
    }
    let (text, head) = in_context(&code, kind);
    *parsed += text.len() as u64;
    let root = SourceFile::parse(&text, EDITION).tree().syntax().clone();
    let opaque = |k: SyntaxKind| {
        matches!(
            k,
            SyntaxKind::MACRO_RULES | SyntaxKind::MODULE | SyntaxKind::EXTERN_CRATE
        )
    };
    if root.descendants().any(|n| opaque(n.kind())) {
        return code;
    }
    let mut pieces = Vec::new();
    for call in root.descendants() {
        let Some((kind, called)) = facts::lone_call(&call) else {
            continue;
        };
        let Some(named) = table.iter().find(|n| n.0 == called).copied() else {
            continue;
        };
        let range = call.text_range();
        let args = ast::MacroCall::cast(call).and_then(|c| c.token_tree());
        let Some(mut got) = args.and_then(|a| named.1.expand_code(a.syntax())) else {
            continue;
        };
        for o in &mut got.origins {
            o.1 -= head;
        }
        if let Some(got) = finish(table, named, got, kind, depth + 1, parsed) {
            let (start, end) = (
                u32::from(range.start()) - head,
                u32::from(range.end()) - head,
            );
            pieces.push(Piece::new(start, end, got, kind));
        }
    }
    spliced(code, &pieces)
}

/// `code` with each piece in place of its call.
fn spliced(code: Code, pieces: &[Piece]) -> Code {
    if pieces.is_empty() {
        return code;
    }
    let runs = code
        .origins
        .iter()
        .map(|&(off, at, len)| (off, len, at))
        .collect();
    let host = Text {
        text: code.text,
        origins: Some(Origins { runs }),
        lines: Vec::new(),
    };
    let out = build(&host, pieces);
    let runs = out.origins.expect("built").runs;
    Code {
        text: out.text,
        origins: runs
            .into_iter()
            .map(|(off, len, at)| (off, at, len))
            .collect(),
    }
}

/// `code` with the calls of macro `name` in it expanded in place by `rules`, as rustc expands
/// a macro that calls itself: the call is in the textual scope of the first, unless the
/// expansion defines a macro of that name. A call that does not expand stays.
fn inner(
    rules: &MacroRules,
    name: &str,
    code: Code,
    kind: CallKind,
    depth: u32,
    parsed: &mut u64,
) -> Code {
    if depth >= MAX_DEPTH || !may_call(&code.text, name) {
        return code;
    }
    let (text, head) = in_context(&code, kind);
    *parsed += text.len() as u64;
    let root = SourceFile::parse(&text, EDITION).tree().syntax().clone();
    let defines = (root.descendants().filter_map(ast::MacroRules::cast))
        .any(|m| m.name().is_some_and(|n| n.text() == name));
    if defines {
        return code;
    }
    let mut pieces = Vec::new();
    for call in root.descendants() {
        let Some((kind, called)) = facts::lone_call(&call) else {
            continue;
        };
        let range = call.text_range();
        let args = ast::MacroCall::cast(call).and_then(|c| c.token_tree());
        let Some(mut got) = args
            .filter(|_| called == name)
            .and_then(|a| rules.expand_code(a.syntax()))
        else {
            continue;
        };
        for o in &mut got.origins {
            o.1 -= head;
        }
        let got = inner(rules, name, got, kind, depth + 1, parsed);
        if fits(&got, kind, parsed).is_some() {
            let (start, end) = (
                u32::from(range.start()) - head,
                u32::from(range.end()) - head,
            );
            pieces.push(Piece::new(start, end, got, kind));
        }
    }
    spliced(code, &pieces)
}

/// Whether `text` may call the macro `name`: it has the word `name` with a `!` after it.
fn may_call(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name).any(|(at, _)| {
        !text[..at].ends_with(word) && text[at + name.len()..].trim_start().starts_with('!')
    })
}

/// Whether the text of an expansion parses where its call is, and keeps the names of its call
/// apart from the locals of its transcriber. `None` if not.
fn fits(code: &Code, kind: CallKind, parsed: &mut u64) -> Option<()> {
    if nesting(&code.text).0 > MAX_NESTING {
        return None;
    }
    let (text, head) = in_context(code, kind);
    *parsed += text.len() as u64;
    let head = head as usize;
    let parse = SourceFile::parse(&text, EDITION);
    if !parse.errors().is_empty() {
        return None;
    }
    let from_call = |at: usize| {
        let at = (at - head) as u32;
        let i = code.origins.partition_point(|o| o.0 <= at);
        i > 0 && at < code.origins[i - 1].0 + code.origins[i - 1].2
    };
    let root = parse.tree().syntax().clone();
    // The body of the function around a statement.
    let body = root
        .descendants()
        .find(|n| n.kind() == SyntaxKind::STMT_LIST);
    let mut locals = Vec::new();
    let mut named = Vec::new();
    for node in root.descendants() {
        let at = usize::from(node.text_range().start());
        match node.kind() {
            SyntaxKind::IDENT_PAT => {
                let Some(name) = ast::IdentPat::cast(node.clone()).and_then(|p| p.name()) else {
                    continue;
                };
                let at = usize::from(name.syntax().text_range().start());
                if at < head || from_call(at) {
                    continue;
                }
                // A local that a statement macro binds is in scope after the call, in rustc
                // only for the transcriber.
                let top = node
                    .ancestors()
                    .find(|a| a.kind() == SyntaxKind::LET_STMT)
                    .and_then(|l| l.parent())
                    .is_some_and(|p| Some(&p) == body.as_ref());
                if top && kind == CallKind::Stmt {
                    return None;
                }
                locals.push(name.text().to_string());
            }
            SyntaxKind::NAME_REF if at >= head && from_call(at) => {
                named.push(node.text().to_string());
            }
            _ => {}
        }
    }
    locals.sort_unstable();
    (!named.iter().any(|n| locals.binary_search(n).is_ok())).then_some(())
}

/// A macro's name and rules.
type Named = (String, MacroRules);

/// The work of expansion, summed over the runs of one [`Index`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MacroStats {
    /// Rounds that had calls to expand.
    pub rounds: u64,
    /// Files whose text was expanded, once per round.
    pub files: u64,
    /// Calls expanded, self-calls inside expansions not counted.
    pub calls: u64,
    /// Bytes of text parsed: definitions, calls, expansions and expanded files.
    pub parsed: u64,
    /// Facts records read from the store.
    pub read: u64,
    /// Facts and API surface records written, and their bytes.
    pub written: u64,
    pub written_bytes: u64,
}

/// The text of the `macro_rules!` of mark `def` of `file`.
fn def_text<'a>(
    laid: &Laid,
    texts: &'a [Option<Text>],
    (file, def): (u32, u32),
) -> Option<&'a str> {
    let m = &laid.loaded.facts(file).marks[def as usize];
    Some(&texts[file as usize].as_ref()?.text[m.start as usize..m.end as usize])
}

/// The name of the `macro_rules!` of mark `def` of `file`.
fn def_name(laid: &Laid, (file, def): (u32, u32)) -> &str {
    let facts = laid.loaded.facts(file);
    facts.name(facts.defs[facts.marks[def as usize].item as usize].name)
}

/// The name and rules of the `macro_rules!` of mark `def` of `file`, read from its text alone.
fn read_rules(
    laid: &Laid,
    texts: &[Option<Text>],
    key: (u32, u32),
    parsed: &mut u64,
) -> Option<Named> {
    let text = def_text(laid, texts, key)?;
    *parsed += text.len() as u64;
    let tree = SourceFile::parse(text, EDITION).tree();
    let rules = node_at(tree.syntax(), 0, text.len() as u32, SyntaxKind::MACRO_RULES)
        .and_then(ast::MacroRules::cast)?
        .token_tree()
        .and_then(|t| MacroRules::parse(t.syntax()))?;
    Some((def_name(laid, key).to_string(), rules))
}

/// What [`splice`] did: calls expanded and bytes parsed.
#[derive(Clone, Copy, Default)]
struct Work {
    calls: u64,
    parsed: u64,
}

/// Calls that [`Laid::rounds`] gives a thread at a time.
const CALLS_PER_UNIT: usize = 4;

/// A call of a file and the text that replaces it, if it expands; and the work of the call.
type Expansion = (u32, Option<Piece>, Work);

/// The expansion of each call of `calls`, all of one file, in order.
fn expand_calls(
    laid: &Laid,
    texts: &[Option<Text>],
    scopes: &[Vec<(u32, u32)>],
    calls: &[Decision],
) -> Vec<Expansion> {
    let mut out = Vec::with_capacity(calls.len());
    let Some(host) = texts[calls[0].file as usize].as_ref() else {
        return out;
    };
    let facts = laid.loaded.facts(calls[0].file);
    // The rules of each macro, read once per definition.
    let mut rules: Vec<((u32, u32), Option<Named>)> = Vec::new();
    for d in calls {
        let mut work = Work::default();
        let mark = &facts.marks[d.call as usize];
        let MarkKind::Call(kind) = mark.kind else {
            continue;
        };
        // The call alone: its tokens are the same wherever it is.
        let call = &host.text[mark.start as usize..mark.end as usize];
        let own = (d.def_file, d.def);
        let mut table = vec![own];
        // The other macros in scope that a call written by the expansion may name: a name with
        // `!` after it in the call or in the rules of a macro of the table.
        let mut grew = true;
        while grew {
            grew = false;
            for &key in &scopes[d.scope as usize] {
                let name = def_name(laid, key);
                let named =
                    |k: &(u32, u32)| def_text(laid, texts, *k).is_some_and(|t| may_call(t, name));
                if !table.contains(&key) && (may_call(call, name) || table.iter().any(named)) {
                    table.push(key);
                    grew = true;
                }
            }
        }
        for &key in &table {
            if !rules.iter().any(|r| r.0 == key) {
                rules.push((key, read_rules(laid, texts, key, &mut work.parsed)));
            }
        }
        let rules_of =
            |key: (u32, u32)| rules.iter().find(|r| r.0 == key).and_then(|r| r.1.as_ref());
        let table: Vec<&Named> = table.iter().filter_map(|&k| rules_of(k)).collect();
        let code = rules_of(own).and_then(|named| {
            work.parsed += call.len() as u64;
            let tree = SourceFile::parse(call, EDITION).tree();
            let args = node_at(
                tree.syntax(),
                0,
                mark.end - mark.start,
                SyntaxKind::MACRO_CALL,
            )
            .and_then(ast::MacroCall::cast)?
            .token_tree()?;
            let mut code = named.1.expand_code(args.syntax())?;
            for o in &mut code.origins {
                o.1 += mark.start;
            }
            finish(&table, named, code, kind, 0, &mut work.parsed)
        });
        let piece = code.map(|code| Piece::new(mark.start, mark.end, code, kind));
        out.push((mark.start, piece, work));
    }
    out
}

/// The text of `file` with its calls replaced by their expansions, and its facts. The calls
/// that do not expand stay, and lose their marks.
fn splice(
    laid: &Laid,
    texts: &[Option<Text>],
    file: u32,
    expanded: &[Expansion],
) -> (Option<(Text, Facts)>, Work) {
    let mut work = Work::default();
    let Some(host) = texts[file as usize].as_ref() else {
        return (None, work);
    };
    let facts = laid.loaded.facts(file);
    // The calls that expand, in text order.
    let mut done: Vec<Piece> = Vec::new();
    let mut failed: Vec<u32> = Vec::new();
    for (start, piece, w) in expanded {
        work.parsed += w.parsed;
        if done.last().is_some_and(|l| *start < l.end) {
            // Inside the arguments of a call that expands: the next round sees it again.
            continue;
        }
        match piece {
            Some(p) => done.push(p.clone()),
            None => failed.push(*start),
        }
    }
    work.calls = done.len() as u64;
    // A call that breaks the parse of the file does not expand.
    let mut out = build(host, &done);
    let mut parse = SourceFile::parse(&out.text, EDITION);
    work.parsed += out.text.len() as u64;
    let mut errors = |text: &str| {
        work.parsed += text.len() as u64;
        SourceFile::parse(text, EDITION).errors().len()
    };
    let now = parse.errors().len();
    let before = if now > 0 { errors(&host.text) } else { 0 };
    if now > before {
        let mut kept: Vec<Piece> = Vec::new();
        for p in done {
            kept.push(p);
            if errors(&build(host, &kept).text) > before {
                failed.push(kept.pop().expect("pushed").start);
            }
        }
        done = kept;
        out = build(host, &done);
        parse = SourceFile::parse(&out.text, EDITION);
    }
    let origins = out.origins.as_ref().expect("built");
    let tree = parse.tree();
    let mut new = facts::of_expanded(&tree, origins, &out.lines);
    // A call keeps its mark if it is written by an expansion, or kept its mark before and did
    // not fail now: a call that did not expand is not tried again.
    failed.sort_unstable();
    let mut kept: Vec<u32> = (facts.marks.iter())
        .filter(|m| matches!(m.kind, MarkKind::Call(_)) && failed.binary_search(&m.start).is_err())
        .filter(|m| !done.iter().any(|p| p.start <= m.start && m.start < p.end))
        .map(|m| moved(&done, m.start))
        .collect();
    kept.sort_unstable();
    let written: Vec<(u32, u32)> = (done.iter())
        .map(|p| {
            let start = moved(&done, p.start);
            (start, start + p.text.len() as u32)
        })
        .collect();
    new.marks.retain(|m| {
        !matches!(m.kind, MarkKind::Call(_))
            || kept.binary_search(&m.start).is_ok()
            || written.iter().any(|&(a, b)| a <= m.start && m.start < b)
    });
    (Some((out, new)), work)
}
