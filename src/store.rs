//! Content-addressed file store. Records are immutable, so a write is a tmp file plus rename,
//! and concurrent writers of one key write identical bytes. Each record ends with a short hash
//! of its bytes, so a damaged record is derived again instead of failing every reader.

use std::{
    cell::{Cell, RefCell},
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use crate::INDEX_VERSION;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Space {
    /// Outline, keyed by blob id.
    Outline,
    /// Symbol tree node, keyed by tree id.
    Symtree,
    /// Name hashes of the subtree under a symbol tree node, keyed by tree id. Only derivation
    /// reads them, to build the parent's summaries.
    Names,
    /// Facts for name resolution, keyed by blob id.
    Facts,
    /// Facts with the marks that macro expansion walks (`--macros`), keyed by blob id; and the
    /// facts of files with expanded calls, keyed by a hash of the blob and the calls.
    MacroFacts,
    /// Marks for `impact`, keyed by blob id.
    Marks,
    /// Public API surface for `api`, keyed by blob id.
    Api,
    /// Line coverage that `coverage import` stored, keyed by blob id.
    Coverage,
    /// Per-test coverage of a suite: its tests keyed by the tree it was taken at, and the
    /// items each test ran keyed by a hash of that tree and a blob id.
    Suite,
}

impl Space {
    fn dir(self) -> &'static str {
        match self {
            Space::Outline => "outline",
            Space::Symtree => "symtree",
            Space::Names => "names",
            Space::Facts => "facts",
            Space::MacroFacts => "macro-facts",
            Space::Marks => "marks",
            Space::Api => "api",
            Space::Coverage => "coverage",
            Space::Suite => "suite",
        }
    }
}

pub struct Store {
    root: PathBuf,
    io: Counters,
    cache: RefCell<Cache>,
}

/// Records kept in memory after a read or a write, for a process that runs many queries.
/// Records are immutable, so a kept one is always current. The bytes sit in one arena; the
/// index is sorted by key. When a record does not fit, everything is dropped at once.
#[derive(Default)]
struct Cache {
    capacity: usize,
    arena: Vec<u8>,
    /// `(key, start, length)` of each record in the arena, sorted by key.
    index: Vec<(Key, u32, u32)>,
}

/// A record's space and its object id as bytes: hex digits, two to a byte.
type Key = (Space, [u8; 32]);

fn key(space: Space, id: &str) -> Option<Key> {
    let mut k = [0; 32];
    let hex = id.as_bytes();
    if hex.len() > 64 || !hex.len().is_multiple_of(2) {
        return None;
    }
    for (i, pair) in hex.chunks(2).enumerate() {
        let text = std::str::from_utf8(pair).ok()?;
        k[i] = u8::from_str_radix(text, 16).ok()?;
    }
    Some((space, k))
}

impl Cache {
    fn get(&self, k: &Key) -> Option<&[u8]> {
        let i = self.index.binary_search_by(|e| e.0.cmp(k)).ok()?;
        let (_, start, len) = self.index[i];
        Some(&self.arena[start as usize..][..len as usize])
    }

    /// Keeps a record. Returns whether it emptied the cache to make room.
    fn put(&mut self, k: Key, bytes: &[u8]) -> bool {
        if bytes.len() > self.capacity {
            return false;
        }
        let Err(i) = self.index.binary_search_by(|e| e.0.cmp(&k)) else {
            return false;
        };
        let evict = self.arena.len() + bytes.len() > self.capacity;
        if evict {
            self.arena.clear();
            self.index.clear();
        }
        let i = if evict { 0 } else { i };
        let start = self.arena.len() as u32;
        self.arena.extend_from_slice(bytes);
        self.index.insert(i, (k, start, bytes.len() as u32));
        evict
    }
}

/// Record reads and writes of one [`Store`]: the work that `NANOANALYZER_COUNTERS` prints.
/// A read counts the bytes of the file, check included; a missing record counts as a miss.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreIo {
    pub reads: u64,
    pub read_bytes: u64,
    pub misses: u64,
    pub writes: u64,
    pub write_bytes: u64,
    /// Reads served from memory, and their bytes. They count in neither `reads` nor `misses`.
    pub cache_hits: u64,
    pub cache_hit_bytes: u64,
    /// The records and bytes held in memory now.
    pub cache_records: u64,
    pub cache_bytes: u64,
    /// Times the memory was emptied to make room.
    pub cache_evictions: u64,
}

/// The counters behind [`StoreIo`]. A store is used by one thread.
#[derive(Default)]
struct Counters {
    reads: Cell<u64>,
    read_bytes: Cell<u64>,
    misses: Cell<u64>,
    writes: Cell<u64>,
    write_bytes: Cell<u64>,
    cache_hits: Cell<u64>,
    cache_hit_bytes: Cell<u64>,
    cache_evictions: Cell<u64>,
}

fn bump(c: &Cell<u64>, n: u64) {
    c.set(c.get() + n);
}

impl Store {
    /// Opens the store at `root/v<INDEX_VERSION>`.
    pub fn open(root: &Path) -> Store {
        Store {
            root: root.join(format!("v{INDEX_VERSION}")),
            io: Counters::default(),
            cache: RefCell::default(),
        }
    }

    /// Keeps up to `bytes` of records in memory: those read and those written.
    pub fn with_cache(self, bytes: usize) -> Store {
        // Offsets in the arena are `u32`.
        self.cache.borrow_mut().capacity = bytes.min(u32::MAX as usize);
        self
    }

    /// The bytes of records that this store keeps in memory, at most.
    pub fn cache_capacity(&self) -> usize {
        self.cache.borrow().capacity
    }

    fn keep(&self, space: Space, id: &str, bytes: &[u8]) {
        let mut cache = self.cache.borrow_mut();
        if cache.capacity > 0
            && let Some(k) = key(space, id)
            && cache.put(k, bytes)
        {
            bump(&self.io.cache_evictions, 1);
        }
    }

    /// The reads and writes of this store so far.
    pub fn io(&self) -> StoreIo {
        let c = &self.io;
        StoreIo {
            reads: c.reads.get(),
            read_bytes: c.read_bytes.get(),
            misses: c.misses.get(),
            writes: c.writes.get(),
            write_bytes: c.write_bytes.get(),
            cache_hits: c.cache_hits.get(),
            cache_hit_bytes: c.cache_hit_bytes.get(),
            cache_records: self.cache.borrow().index.len() as u64,
            cache_bytes: self.cache.borrow().arena.len() as u64,
            cache_evictions: c.cache_evictions.get(),
        }
    }

    /// `$NANOANALYZER_STORE`, else `~/.nanoanalyzer/store`. An empty value of either variable
    /// counts as unset, so it does not put the store in the current directory.
    pub fn default_root() -> io::Result<PathBuf> {
        if let Some(dir) = std::env::var_os("NANOANALYZER_STORE")
            && !dir.is_empty()
        {
            return Ok(PathBuf::from(dir));
        }
        let home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .ok_or_else(|| io::Error::other("neither NANOANALYZER_STORE nor HOME is set"))?;
        Ok(PathBuf::from(home).join(".nanoanalyzer").join("store"))
    }

    fn path(&self, space: Space, id: &str) -> PathBuf {
        let (head, tail) = id.split_at(2.min(id.len()));
        self.root.join(space.dir()).join(head).join(tail)
    }

    /// The record, or `None` if it is missing. A record that fails its check, such as one cut
    /// short by a crash, reads as missing, so the caller derives it again and replaces it.
    pub fn get(&self, space: Space, id: &str) -> io::Result<Option<Vec<u8>>> {
        if let Some(k) = key(space, id)
            && let Some(bytes) = self.cache.borrow().get(&k)
        {
            bump(&self.io.cache_hits, 1);
            bump(&self.io.cache_hit_bytes, bytes.len() as u64);
            return Ok(Some(bytes.to_vec()));
        }
        let path = self.path(space, id);
        match fs::read(&path) {
            Ok(b) => {
                bump(&self.io.reads, 1);
                bump(&self.io.read_bytes, b.len() as u64);
                let record = checked(b);
                if let Some(r) = &record {
                    self.keep(space, id, r);
                }
                Ok(record)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                bump(&self.io.misses, 1);
                Ok(None)
            }
            Err(e) => Err(at(&path)(e)),
        }
    }

    /// Whether a record is kept in memory or its file exists, without reading or checking it.
    pub fn exists(&self, space: Space, id: &str) -> bool {
        let kept = key(space, id).is_some_and(|k| self.cache.borrow().get(&k).is_some());
        kept || self.path(space, id).is_file()
    }

    /// Whether [`Store::get`] would return the record: a damaged record counts as missing.
    pub fn contains(&self, space: Space, id: &str) -> bool {
        matches!(self.get(space, id), Ok(Some(_)))
    }

    pub fn put(&self, space: Space, id: &str, bytes: &[u8]) -> io::Result<()> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let path = self.path(space, id);
        let dir = path.parent().expect("store path has a parent");
        fs::create_dir_all(dir).map_err(at(dir))?;
        let tmp = dir.join(format!(
            ".tmp-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut record = Vec::with_capacity(bytes.len() + CHECK);
        record.extend_from_slice(bytes);
        record.extend_from_slice(&check(bytes));
        bump(&self.io.writes, 1);
        bump(&self.io.write_bytes, record.len() as u64);
        self.keep(space, id, bytes);
        fs::write(&tmp, record)
            .map_err(at(&tmp))
            .and_then(|()| fs::rename(&tmp, &path).map_err(at(&path)))
            .inspect_err(|_| {
                let _ = fs::remove_file(&tmp);
            })
    }
}

/// Length of the check after each record: the first bytes of the BLAKE3 hash of the record.
/// Records are renamed into place without an fsync, so a crash can leave one empty or cut.
const CHECK: usize = 8;

fn check(bytes: &[u8]) -> [u8; CHECK] {
    blake3::hash(bytes).as_bytes()[..CHECK]
        .try_into()
        .expect("hash is longer than the check")
}

/// The record without its check, if the check matches.
fn checked(mut b: Vec<u8>) -> Option<Vec<u8>> {
    let n = b.len().checked_sub(CHECK)?;
    if b[n..] != check(&b[..n]) {
        return None;
    }
    b.truncate(n);
    Some(b)
}

/// Adds the path to an I/O error, keeping its kind.
fn at(path: &Path) -> impl FnOnce(io::Error) -> io::Error + '_ {
    move |e| io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}
