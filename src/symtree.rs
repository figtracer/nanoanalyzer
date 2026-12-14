//! Merkle symbol tree: one node per directory, stored by tree id. A node lists the `.rs` files
//! and the non-empty subdirectories with their digests. A file's digest is the hash of its
//! encoded outline; a directory's digest is the hash of its encoded node.
//!
//! Each entry also carries two Bloom filters over the names under it: the names that `defs`
//! can find, and the identifiers that `refs` can find. A query skips an entry whose filter does
//! not contain its name, so it reads only the subtrees and outlines that can match. To build a
//! node's filters, derivation needs the exact name sets of its subdirectories, so each node has
//! a [`Names`] record beside it.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use crate::{
    codec::{Reader, Writer},
    facts::Facts,
    marks::Marks,
    outline::{self, Kind, Outline},
    source::{EntryKind, ObjectId, ObjectSource, TreeEntry},
    store::{Space, Store},
    worker::{Job, Worker},
};

const MAGIC: &[u8; 4] = b"NAST";
const FORMAT: u8 = 2;
const NAMES_MAGIC: &[u8; 4] = b"NANM";
const NAMES_FORMAT: u8 = 1;

pub type Digest = [u8; 32];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
    pub id: ObjectId,
    pub digest: Digest,
    /// The names of items, fields and variants under the entry, as `defs` matches them.
    pub defs: Bloom,
    /// The identifiers under the entry, as `refs` matches them.
    pub idents: Bloom,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Node {
    pub entries: Vec<Entry>,
}

impl Node {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.fixed(MAGIC);
        w.u8(FORMAT);
        w.varint(self.entries.len() as u64);
        for e in &self.entries {
            w.str(&e.name);
            w.u8(match e.kind {
                EntryKind::Blob => 0,
                EntryKind::Tree => 1,
            });
            w.str(&e.id);
            w.fixed(&e.digest);
            w.bytes(&e.defs.bits);
            w.bytes(&e.idents.bits);
        }
        w.buf
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Node> {
        let mut r = Reader::new(bytes);
        r.header(MAGIC, FORMAT)?;
        let n = r.count()?;
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            entries.push(Entry {
                name: r.str()?,
                kind: match r.u8()? {
                    0 => EntryKind::Blob,
                    1 => EntryKind::Tree,
                    _ => return Err(crate::codec::invalid("unknown entry kind")),
                },
                id: r.str()?,
                digest: r.array()?,
                defs: Bloom::read(&mut r)?,
                idents: Bloom::read(&mut r)?,
            });
        }
        r.finish()?;
        Ok(Node { entries })
    }
}

/// A Bloom filter over [`name_hash`] values. The filter of an empty set has no bits and
/// contains nothing. It has about 12 bits per name and 5 probes, so about 0.5% false positives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bloom {
    bits: Vec<u8>,
}

const BLOOM_BITS_PER_NAME: usize = 12;
const BLOOM_PROBES: u32 = 5;

impl Bloom {
    /// The filter of a set of hashes.
    pub fn new(hashes: &[u64]) -> Bloom {
        if hashes.is_empty() {
            return Bloom::default();
        }
        let mut bloom = Bloom {
            bits: vec![0; (hashes.len() * BLOOM_BITS_PER_NAME).div_ceil(8).max(8)],
        };
        for &h in hashes {
            for bit in probes(bloom.bits.len(), h) {
                bloom.bits[bit / 8] |= 1 << (bit % 8);
            }
        }
        bloom
    }

    /// Whether the set may contain the hash. False means it does not.
    pub fn contains(&self, h: u64) -> bool {
        !self.bits.is_empty()
            && probes(self.bits.len(), h).all(|bit| self.bits[bit / 8] & (1 << (bit % 8)) != 0)
    }

    fn read(r: &mut Reader) -> io::Result<Bloom> {
        let n = r.count()?;
        Ok(Bloom {
            bits: r.fixed(n)?.to_vec(),
        })
    }
}

/// The bit positions of a hash in a filter of `len` bytes: double hashing, each value mapped
/// to the bit range by a multiply.
fn probes(len: usize, h: u64) -> impl Iterator<Item = usize> {
    let m = len as u64 * 8;
    let (h1, h2) = (h as u32, (h >> 32) as u32 | 1);
    (0..BLOOM_PROBES).map(move |i| {
        let x = h1.wrapping_add(i.wrapping_mul(h2));
        ((u64::from(x) * m) >> 32) as usize
    })
}

/// A stable 64-bit hash of a name: FNV-1a, then the SplitMix64 finalizer to spread the bits.
pub fn name_hash(name: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// The sorted, deduplicated name hashes of a file or a subtree: the summary that its entry's
/// filters are built from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Names {
    pub defs: Vec<u64>,
    pub idents: Vec<u64>,
}

impl Names {
    /// The names of one file. Names are matched without their raw `r#` prefix.
    pub fn of_outline(o: &Outline) -> Names {
        let items = o
            .items
            .iter()
            .filter(|it| !matches!(it.kind, Kind::Use | Kind::Impl))
            .map(|it| it.name.as_str());
        let defs = items.chain(o.defs.iter().map(|d| d.name.as_str()));
        let mut n = Names {
            defs: defs
                .map(|s| name_hash(s.strip_prefix("r#").unwrap_or(s)))
                .collect(),
            idents: o.idents.iter().map(|s| name_hash(s)).collect(),
        };
        n.normalize();
        n
    }

    fn extend(&mut self, other: Names) {
        self.defs.extend(other.defs);
        self.idents.extend(other.idents);
    }

    fn normalize(&mut self) {
        for v in [&mut self.defs, &mut self.idents] {
            v.sort_unstable();
            v.dedup();
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.fixed(NAMES_MAGIC);
        w.u8(NAMES_FORMAT);
        for v in [&self.defs, &self.idents] {
            w.varint(v.len() as u64);
            for h in v {
                w.fixed(&h.to_le_bytes());
            }
        }
        w.buf
    }

    fn decode(bytes: &[u8]) -> io::Result<Names> {
        let mut r = Reader::new(bytes);
        r.header(NAMES_MAGIC, NAMES_FORMAT)?;
        let mut list = || -> io::Result<Vec<u64>> {
            let n = r.count()?;
            (0..n).map(|_| Ok(u64::from_le_bytes(r.array()?))).collect()
        };
        let names = Names {
            defs: list()?,
            idents: list()?,
        };
        r.finish()?;
        Ok(names)
    }
}

/// Derivation work done by one [`Index`]. Reuse means the record was already in the store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub blobs_parsed: u64,
    pub blobs_reused: u64,
    pub nodes_built: u64,
    pub nodes_reused: u64,
}

/// Facts records that one [`Index`] parsed, and those it read from the store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FactStats {
    pub parsed: u64,
    pub reused: u64,
}

/// Records read by queries through one [`Index`]: symbol tree nodes, outlines and source
/// blobs. Derivation does not count here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reads {
    pub nodes: u64,
    pub outlines: u64,
    pub blobs: u64,
}

/// The jobs of the side workers, in order.
const SIDE_JOBS: [Job; 4] = [Job::Facts, Job::MacroFacts, Job::Marks, Job::Api];

pub struct Index<S> {
    pub source: S,
    pub store: Store,
    pub stats: Stats,
    pub fact_stats: FactStats,
    /// As `fact_stats`, for marks records.
    pub mark_stats: FactStats,
    /// As `fact_stats`, for API surface records.
    pub api_stats: FactStats,
    /// Whether worlds built through this index expand macro calls.
    pub macros: crate::macros::Macros,
    /// The work of `macro_rules!` expansion, see [`crate::macros`].
    pub macro_stats: crate::macros::MacroStats,
    pub reads: Reads,
    /// The trees derived so far. In a partial clone, a prefetch looks for missing blobs under
    /// them.
    roots: Vec<ObjectId>,
    /// Blobs that a prefetch of outlines has made local. Reading their outlines needs no
    /// second walk of the trees.
    prefetched: BTreeSet<ObjectId>,
    /// Where files are parsed: in a child process if set, else in this process.
    worker: Option<Worker>,
    /// As `worker`, for facts, marks and API surfaces, in the order of [`SIDE_JOBS`].
    side_workers: [Option<Worker>; 4],
    /// Indexed entries of the trees that [`Index::needed_blobs`] read, until the derivation
    /// that follows takes them, so that each tree is read from the source once.
    trees: BTreeMap<ObjectId, Vec<TreeEntry>>,
    /// Outlines that [`Index::parse_ahead`] parsed, by blob, until the derivation that
    /// follows stores them.
    ahead: BTreeMap<ObjectId, Vec<u8>>,
    /// Parse processes started by [`Index::parse_ahead`].
    ahead_processes: u64,
}

impl<S: ObjectSource> Index<S> {
    pub fn new(source: S, store: Store) -> Self {
        Index {
            source,
            store,
            stats: Stats::default(),
            fact_stats: FactStats::default(),
            mark_stats: FactStats::default(),
            api_stats: FactStats::default(),
            macros: Default::default(),
            macro_stats: Default::default(),
            reads: Reads::default(),
            roots: Vec::new(),
            prefetched: BTreeSet::new(),
            trees: BTreeMap::new(),
            ahead: BTreeMap::new(),
            ahead_processes: 0,
            worker: None,
            side_workers: [None, None, None, None],
        }
    }

    /// Parses files in a child process from now on, so that a parser that crashes fails the
    /// file instead of aborting this process. See [`Worker`].
    pub fn parse_in_child(&mut self, worker: Worker) {
        self.worker = Some(worker);
        self.side_workers = SIDE_JOBS.map(|job| Some(Worker::of(job)));
    }

    /// The parse processes started so far, if files are parsed in a child process.
    pub fn parse_processes(&self) -> u64 {
        let started = |w: &Option<Worker>| w.as_ref().map_or(0, Worker::processes_started);
        let workers = std::iter::once(&self.worker).chain(&self.side_workers);
        self.ahead_processes + workers.map(started).sum::<u64>()
    }

    /// Derives the symbol tree for `tree` and returns its root digest. Only trees and blobs
    /// missing from the store are read and parsed.
    pub fn derive(&mut self, tree: &str) -> io::Result<Digest> {
        self.add_root(tree);
        if let Some(bytes) = self.stored_node(tree)? {
            return Ok(digest(&bytes));
        }
        let blobs = self.tree_blobs(tree)?;
        if self.source.partial() {
            self.source.prefetch(&[tree.to_string()], &blobs)?;
        }
        self.ahead = self.parse_ahead(Job::Outline, &blobs)?;
        let derived = self.derive_tree(tree, false, 0);
        self.trees.clear();
        self.ahead.clear();
        Ok(derived?.0)
    }

    /// The `.rs` blobs that deriving `tree` will parse, sorted and without duplicates.
    fn tree_blobs(&mut self, tree: &str) -> io::Result<Vec<ObjectId>> {
        let mut blobs = Vec::new();
        self.needed_blobs(tree, false, &mut blobs, 0)?;
        blobs.sort_unstable();
        blobs.dedup();
        Ok(blobs)
    }

    /// Parses `blobs` in several child processes at once and returns their records by blob,
    /// for the derivation that follows. Only when files are parsed in a child process. Each batch is split up front into one contiguous slice per
    /// process, by size, and each process parses its slice on a thread of its own; nothing is
    /// shared until the threads are joined. Before each batch, files whose outlines another
    /// command stored meanwhile are dropped, so that commands that share a store share work.
    /// A file that fails is left out: the derivation parses it again and reports it.
    fn parse_ahead(
        &mut self,
        job: Job,
        blobs: &[ObjectId],
    ) -> io::Result<BTreeMap<ObjectId, Vec<u8>>> {
        let mut ahead = BTreeMap::new();
        let processes = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(MAX_PARSE_PROCESSES);
        if self.worker.is_none() || processes < 2 || blobs.len() < 2 {
            return Ok(ahead);
        }
        // Started here, one after another: see `Worker::start`.
        let mut workers: Vec<Worker> = (0..processes).map(|_| Worker::of(job)).collect();
        for w in &mut workers {
            if w.start().is_err() {
                return Ok(ahead);
            }
        }
        for chunk in blobs.chunks(PARSE_AHEAD_BATCH) {
            let batch: Vec<&ObjectId> = chunk
                .iter()
                .filter(|b| !self.stored(job.space(), b))
                .collect();
            let mut sources = Vec::with_capacity(batch.len());
            for id in &batch {
                sources.push(self.source.blob(id)?);
            }
            let share = sources
                .iter()
                .map(Vec::len)
                .sum::<usize>()
                .div_ceil(processes);
            // Contiguous slices of about `share` bytes each, at most one per process.
            let mut slices = Vec::new();
            let (mut start, mut size) = (0, 0);
            for (i, src) in sources.iter().enumerate() {
                size += src.len();
                if size >= share.max(1) || i + 1 == sources.len() {
                    slices.push(&sources[start..=i]);
                    (start, size) = (i + 1, 0);
                }
            }
            // A slice whose thread cannot start, as under an address-space limit, is not
            // parsed ahead: the walk parses its files.
            let parsed: Vec<Vec<io::Result<Vec<u8>>>> = std::thread::scope(|s| {
                let threads: Vec<_> = slices
                    .iter()
                    .zip(workers.iter_mut())
                    .map(|(slice, w)| {
                        let t = std::thread::Builder::new().stack_size(AHEAD_STACK);
                        t.spawn_scoped(s, move || slice.iter().map(|src| w.record(src)).collect())
                            .ok()
                    })
                    .collect();
                threads
                    .into_iter()
                    .zip(&slices)
                    .map(|(t, slice)| match t {
                        Some(t) => t.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
                        None => slice
                            .iter()
                            .map(|_| Err(io::ErrorKind::Other.into()))
                            .collect(),
                    })
                    .collect()
            });
            for (id, record) in batch.into_iter().zip(parsed.into_iter().flatten()) {
                if let Ok(bytes) = record {
                    ahead.insert(id.clone(), bytes);
                }
            }
        }
        self.ahead_processes += workers.iter().map(Worker::processes_started).sum::<u64>();
        Ok(ahead)
    }

    /// The stored node of `tree`, counted as reused.
    fn stored_node(&mut self, tree: &str) -> io::Result<Option<Vec<u8>>> {
        let bytes = self.store.get(Space::Symtree, tree)?;
        self.stats.nodes_reused += u64::from(bytes.is_some());
        Ok(bytes)
    }

    /// The indexed entries of a tree: from [`Index::trees`] if a walk read them, else from the
    /// source.
    fn tree_entries(&mut self, tree: &str) -> io::Result<Vec<TreeEntry>> {
        match self.trees.remove(tree) {
            Some(entries) => Ok(entries),
            None => Ok(self
                .source
                .tree(tree)?
                .into_iter()
                .filter(indexed)
                .collect()),
        }
    }

    /// Notes a tree that queries read from without deriving it, such as `item-diff`, so that a
    /// prefetch in a partial clone looks for missing blobs under it.
    pub fn add_root(&mut self, tree: &str) {
        if !self.roots.iter().any(|r| r == tree) {
            self.roots.push(tree.to_string());
        }
    }

    /// In a partial clone, fetches in one round trip the blobs that deriving `tree` will parse.
    fn prefetch_tree(&mut self, tree: &str) -> io::Result<()> {
        if self.source.partial() {
            let blobs = self.tree_blobs(tree)?;
            self.source.prefetch(&[tree.to_string()], &blobs)?;
        }
        Ok(())
    }

    /// In a partial clone, fetches in one round trip the blobs of the listed outlines that are
    /// not in the store, which reading them would parse. A derived node does not mean that the
    /// outlines under it can be read: a damaged record reads as missing. Blobs that an earlier
    /// call made local are skipped, so a query that prefetches its files and then reads each
    /// one walks the trees once, not once per file.
    pub fn prefetch_outlines(&mut self, blobs: &[ObjectId]) -> io::Result<()> {
        self.prefetch_records(Space::Outline, blobs)
    }

    /// [`Index::prefetch_outlines`], for the records of `space`.
    /// Makes `blobs` local in a partial clone, in one fetch, before they are read.
    pub fn prefetch_blobs(&mut self, blobs: &[ObjectId]) -> io::Result<()> {
        if !self.source.partial() || self.roots.is_empty() {
            return Ok(());
        }
        let mut want: Vec<ObjectId> = (blobs.iter())
            .filter(|b| !self.prefetched.contains(*b))
            .cloned()
            .collect();
        want.sort_unstable();
        want.dedup();
        if want.is_empty() {
            return Ok(());
        }
        self.source.prefetch(&self.roots, &want)?;
        self.prefetched.extend(want);
        Ok(())
    }

    fn prefetch_records(&mut self, space: Space, blobs: &[ObjectId]) -> io::Result<()> {
        if !self.source.partial() || self.roots.is_empty() {
            return Ok(());
        }
        let mut want: Vec<ObjectId> = blobs
            .iter()
            .filter(|b| !self.prefetched.contains(*b) && !self.store.contains(space, b))
            .cloned()
            .collect();
        want.sort_unstable();
        want.dedup();
        if want.is_empty() {
            return Ok(());
        }
        self.source.prefetch(&self.roots, &want)?;
        self.prefetched.extend(want);
        Ok(())
    }

    /// Makes the outlines of `blobs` ready to read: fetches them in a partial clone and parses
    /// the ones not stored in several processes at once (see [`Index::parse_ahead`]).
    pub fn prepare_outlines(&mut self, blobs: &[ObjectId]) -> io::Result<()> {
        self.prefetch_outlines(blobs)?;
        let mut missing: Vec<ObjectId> = blobs
            .iter()
            .filter(|b| !self.stored(Space::Outline, b))
            .cloned()
            .collect();
        missing.sort_unstable();
        missing.dedup();
        self.ahead = self.parse_ahead(Job::Outline, &missing)?;
        Ok(())
    }

    /// The facts of the files `blobs`, in their order: read from the store, else parsed, in
    /// several processes at once, and stored. `blobs` is sorted and has no duplicates.
    pub fn facts(&mut self, blobs: &[ObjectId]) -> io::Result<Vec<Facts>> {
        let job = match self.macros {
            crate::macros::Macros::Off => Job::Facts,
            crate::macros::Macros::On => Job::MacroFacts,
        };
        let (records, stats) = self.records(job, blobs)?;
        self.fact_stats.parsed += stats.parsed;
        self.fact_stats.reused += stats.reused;
        records.iter().map(|b| Facts::decode(b)).collect()
    }

    /// As [`Index::facts`], for the marks.
    pub fn marks(&mut self, blobs: &[ObjectId]) -> io::Result<Vec<Marks>> {
        let (records, stats) = self.records(Job::Marks, blobs)?;
        self.mark_stats.parsed += stats.parsed;
        self.mark_stats.reused += stats.reused;
        records.iter().map(|b| Marks::decode(b)).collect()
    }

    /// As [`Index::facts`], for the API surfaces.
    pub fn surfaces(&mut self, blobs: &[ObjectId]) -> io::Result<Vec<crate::api::Surface>> {
        let (records, stats) = self.records(Job::Api, blobs)?;
        self.api_stats.parsed += stats.parsed;
        self.api_stats.reused += stats.reused;
        records
            .iter()
            .map(|b| crate::api::Surface::decode(b))
            .collect()
    }

    /// The records of `job` for the files `blobs`, in their order, and how many were parsed
    /// and how many read from the store.
    fn records(&mut self, job: Job, blobs: &[ObjectId]) -> io::Result<(Vec<Vec<u8>>, FactStats)> {
        let space = job.space();
        self.prefetch_records(space, blobs)?;
        let missing: Vec<ObjectId> = blobs
            .iter()
            .filter(|b| !self.stored(space, b))
            .cloned()
            .collect();
        let mut ahead = self.parse_ahead(job, &missing)?;
        let side = SIDE_JOBS
            .iter()
            .position(|&j| j == job)
            .expect("a side job");
        let worker = &mut self.side_workers[side];
        let mut stats = FactStats::default();
        let mut out = Vec::with_capacity(blobs.len());
        for blob in blobs {
            if let Some(bytes) = self.store.get(space, blob)? {
                stats.reused += 1;
                out.push(bytes);
                continue;
            }
            let bytes = match (ahead.remove(blob), worker.as_mut()) {
                (Some(bytes), _) => bytes,
                (None, Some(w)) => w.record(&self.source.blob(blob)?)?,
                (None, None) => job.parse(&self.source.blob(blob)?)?,
            };
            self.store.put(space, blob, &bytes)?;
            stats.parsed += 1;
            out.push(bytes);
        }
        Ok((out, stats))
    }

    /// Whether a record is in the store. In a partial clone the record is read and checked,
    /// so that a damaged one counts as missing and its blobs are fetched; elsewhere only its
    /// file is looked up, and a damaged record is parsed again when it is read.
    fn stored(&self, space: Space, id: &str) -> bool {
        match self.source.partial() {
            true => self.store.contains(space, id),
            false => self.store.exists(space, id),
        }
    }

    /// The `.rs` blobs that deriving `tree` will read: those whose outlines are not in the
    /// store, under trees that are not in the store. With `want_names`, as for a subdirectory,
    /// a stored tree whose names record is not in the store counts too, because
    /// [`Index::tree_names`] rebuilds the names from its files' outlines.
    fn needed_blobs(
        &mut self,
        tree: &str,
        want_names: bool,
        out: &mut Vec<ObjectId>,
        depth: usize,
    ) -> io::Result<()> {
        if self.stored(Space::Symtree, tree) && (!want_names || self.stored(Space::Names, tree)) {
            return Ok(());
        }
        let entries = self.tree_entries(tree)?;
        for e in &entries {
            match e.kind {
                EntryKind::Tree => self.needed_blobs(&e.id, true, out, deeper(depth)?)?,
                EntryKind::Blob if !self.stored(Space::Outline, &e.id) => out.push(e.id.clone()),
                EntryKind::Blob => {}
            }
        }
        self.trees.insert(tree.to_string(), entries);
        Ok(())
    }

    /// Returns the digest, whether the node has any entries, and with `want_names` (or when the
    /// node is built) the names under it.
    fn derive_tree(
        &mut self,
        tree: &str,
        want_names: bool,
        depth: usize,
    ) -> io::Result<(Digest, bool, Option<Names>)> {
        if let Some(bytes) = self.stored_node(tree)? {
            let node = Node::decode(&bytes)?;
            let names = if want_names {
                Some(self.tree_names(tree, &node, depth)?)
            } else {
                None
            };
            return Ok((digest(&bytes), !node.entries.is_empty(), names));
        }
        let mut node = Node::default();
        let mut all = Names::default();
        for e in self.tree_entries(tree)? {
            let (digest, names) = match e.kind {
                EntryKind::Tree => {
                    let below = deeper(depth)?;
                    match self
                        .derive_tree(&e.id, true, below)
                        .map_err(|r| at(r, &e.name))?
                    {
                        (d, true, Some(names)) => (d, names),
                        _ => continue,
                    }
                }
                EntryKind::Blob => self.derive_blob(&e.id).map_err(|r| at(r, &e.name))?,
            };
            node.entries.push(Entry {
                name: e.name,
                kind: e.kind,
                id: e.id,
                digest,
                defs: Bloom::new(&names.defs),
                idents: Bloom::new(&names.idents),
            });
            all.extend(names);
        }
        all.normalize();
        // The names first: a node in the store means its names are there too.
        self.store.put(Space::Names, tree, &all.encode())?;
        let bytes = node.encode();
        self.store.put(Space::Symtree, tree, &bytes)?;
        self.stats.nodes_built += 1;
        Ok((digest(&bytes), !node.entries.is_empty(), Some(all)))
    }

    /// The names under a stored node: its names record, or if that is missing, the union of
    /// its entries' names.
    fn tree_names(&mut self, tree: &str, node: &Node, depth: usize) -> io::Result<Names> {
        if let Some(bytes) = self.store.get(Space::Names, tree)? {
            return Names::decode(&bytes);
        }
        let mut all = Names::default();
        for e in &node.entries {
            all.extend(match e.kind {
                EntryKind::Tree => self
                    .derive_tree(&e.id, true, deeper(depth)?)?
                    .2
                    .unwrap_or_default(),
                EntryKind::Blob => self.derive_blob(&e.id)?.1,
            });
        }
        all.normalize();
        self.store.put(Space::Names, tree, &all.encode())?;
        Ok(all)
    }

    fn derive_blob(&mut self, blob: &str) -> io::Result<(Digest, Names)> {
        let (bytes, outline) = match self.store.get(Space::Outline, blob)? {
            Some(bytes) => {
                self.stats.blobs_reused += 1;
                let outline = Outline::decode(&bytes)?;
                (bytes, outline)
            }
            None => self.parse_blob(blob)?,
        };
        Ok((digest(&bytes), Names::of_outline(&outline)))
    }

    /// Parses a blob whose outline is not in the store, and stores the outline. Returns the
    /// record and the outline, so the caller need not read the record back.
    fn parse_blob(&mut self, blob: &str) -> io::Result<(Vec<u8>, Outline)> {
        let bytes = match (self.ahead.remove(blob), &mut self.worker) {
            (Some(bytes), _) => bytes,
            (None, Some(w)) => w.record(&self.source.blob(blob)?)?,
            (None, None) => outline::parse(&self.source.blob(blob)?)?.encode(),
        };
        let outline = Outline::decode(&bytes)?;
        self.store.put(Space::Outline, blob, &bytes)?;
        self.stats.blobs_parsed += 1;
        Ok((bytes, outline))
    }

    pub fn node(&mut self, tree: &str) -> io::Result<Node> {
        self.reads.nodes += 1;
        if let Some(bytes) = self.store.get(Space::Symtree, tree)? {
            return Node::decode(&bytes);
        }
        // A damaged node under a derived root: derive it again, with its prefetch.
        self.prefetch_tree(tree)?;
        self.derive_tree(tree, false, 0)?;
        let bytes = self
            .store
            .get(Space::Symtree, tree)?
            .ok_or_else(|| io::Error::other("node vanished"))?;
        Node::decode(&bytes)
    }

    /// The outline of the file at `path`: [`Index::outline`], with the path in front of a
    /// refused file's error.
    pub fn outline_at(&mut self, blob: &str, path: &str) -> io::Result<Outline> {
        self.outline(blob).map_err(|e| at(e, path))
    }

    /// [`Index::outline_at`] without a fetch: an error if a partial clone lacks the blob and
    /// the store the outline.
    pub fn local_outline_at(&mut self, blob: &str, path: &str) -> io::Result<Outline> {
        if self.source.partial()
            && !self.stored(Space::Outline, blob)
            && !self.source.present(blob)?
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("blob {blob} of `{path}` is not in the partial clone"),
            ));
        }
        self.outline_at(blob, path)
    }

    pub fn outline(&mut self, blob: &str) -> io::Result<Outline> {
        self.reads.outlines += 1;
        if let Some(bytes) = self.store.get(Space::Outline, blob)? {
            return Outline::decode(&bytes);
        }
        self.prefetch_outlines(&[blob.to_string()])?;
        Ok(self.parse_blob(blob)?.1)
    }

    /// All indexed `.rs` files under `tree` as `(path, blob id)`, in tree order.
    pub fn files(&mut self, tree: &str) -> io::Result<Vec<(String, ObjectId)>> {
        self.files_where(tree, |_| true)
    }

    /// The indexed `.rs` files under `tree` whose entry and every ancestor entry pass `keep`,
    /// in tree order. A subtree whose entry fails is not read.
    pub fn files_where(
        &mut self,
        tree: &str,
        keep: impl Fn(&Entry) -> bool,
    ) -> io::Result<Vec<(String, ObjectId)>> {
        let mut out = Vec::new();
        self.collect_files(tree, "", &keep, &mut out, 0)?;
        Ok(out)
    }

    fn collect_files(
        &mut self,
        tree: &str,
        prefix: &str,
        keep: &impl Fn(&Entry) -> bool,
        out: &mut Vec<(String, ObjectId)>,
        depth: usize,
    ) -> io::Result<()> {
        for e in self.node(tree)?.entries {
            if !keep(&e) {
                continue;
            }
            let path = join(prefix, &e.name);
            match e.kind {
                EntryKind::Tree => self.collect_files(&e.id, &path, keep, out, deeper(depth)?)?,
                EntryKind::Blob => out.push((path, e.id)),
            }
        }
        Ok(())
    }

    /// The source bytes of a blob, counted in [`Reads::blobs`].
    pub fn blob(&mut self, blob: &str) -> io::Result<Vec<u8>> {
        self.reads.blobs += 1;
        self.source.blob(blob)
    }

    /// Blob id of the indexed `.rs` file at `path`, if there is one.
    pub fn find_file(&mut self, tree: &str, path: &str) -> io::Result<Option<ObjectId>> {
        let mut tree = tree.to_string();
        let mut parts = path.trim_matches('/').split('/').peekable();
        while let Some(part) = parts.next() {
            let Some(e) = self
                .node(&tree)?
                .entries
                .into_iter()
                .find(|e| e.name == part)
            else {
                return Ok(None);
            };
            match (e.kind, parts.peek().is_none()) {
                (EntryKind::Blob, true) => return Ok(Some(e.id)),
                (EntryKind::Tree, false) => tree = e.id,
                _ => return Ok(None),
            }
        }
        Ok(None)
    }
}

/// The most parse processes that [`Index::parse_ahead`] runs at once.
const MAX_PARSE_PROCESSES: usize = 8;

/// Stack of a thread that drives a parse process in [`Index::parse_ahead`]. It only checks
/// the nesting bound, which does not recurse, and talks to the process.
const AHEAD_STACK: usize = 1 << 20;

/// The most blobs that [`Index::parse_ahead`] holds in memory at once.
const PARSE_AHEAD_BATCH: usize = 256;

/// Whether a tree entry is indexed: a subdirectory or a `.rs` file.
pub fn indexed(e: &TreeEntry) -> bool {
    e.kind == EntryKind::Tree || e.name.ends_with(".rs")
}

/// The most directories that may nest in a tree, as git's `core.maxTreeDepth`. Deriving and
/// querying recurse once per level, on the command thread, whose stack holds this many levels
/// twice over: a query may derive a damaged node again, from the depth where it reads it.
pub const MAX_TREE_DEPTH: usize = 2048;

/// The depth of a subdirectory of a directory at `depth`, or an error over [`MAX_TREE_DEPTH`].
pub fn deeper(depth: usize) -> io::Result<usize> {
    if depth >= MAX_TREE_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("directories nest deeper than {MAX_TREE_DEPTH} levels"),
        ));
    }
    Ok(depth + 1)
}

pub fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

/// Puts `name` in front of the path of a file that `outline::parse` refused, so that the error
/// names the file as a path from the derived root.
fn at(mut err: io::Error, name: &str) -> io::Error {
    if let Some(r) = err
        .get_mut()
        .and_then(|e| e.downcast_mut::<outline::Refused>())
    {
        r.path = match r.path.as_str() {
            "" => name.to_string(),
            path => format!("{name}/{path}"),
        };
    }
    err
}

pub fn digest(bytes: &[u8]) -> Digest {
    *blake3::hash(bytes).as_bytes()
}

/// Lowercase hex of bytes.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 15)] as char);
    }
    out
}
