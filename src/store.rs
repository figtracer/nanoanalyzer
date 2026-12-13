//! Content-addressed file store. Records are immutable, so a write is a tmp file plus rename,
//! and concurrent writers of one key write identical bytes. Each record ends with a short hash
//! of its bytes, so a damaged record is derived again instead of failing every reader.

use std::{
    cell::Cell,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use crate::INDEX_VERSION;

#[derive(Clone, Copy, Debug)]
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
    /// Marks for `impact`, keyed by blob id.
    Marks,
}

impl Space {
    fn dir(self) -> &'static str {
        match self {
            Space::Outline => "outline",
            Space::Symtree => "symtree",
            Space::Names => "names",
            Space::Facts => "facts",
            Space::Marks => "marks",
        }
    }
}

pub struct Store {
    root: PathBuf,
    io: Counters,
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
}

/// The counters behind [`StoreIo`]. A store is used by one thread.
#[derive(Default)]
struct Counters {
    reads: Cell<u64>,
    read_bytes: Cell<u64>,
    misses: Cell<u64>,
    writes: Cell<u64>,
    write_bytes: Cell<u64>,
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
        let path = self.path(space, id);
        match fs::read(&path) {
            Ok(b) => {
                bump(&self.io.reads, 1);
                bump(&self.io.read_bytes, b.len() as u64);
                Ok(checked(b))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                bump(&self.io.misses, 1);
                Ok(None)
            }
            Err(e) => Err(at(&path)(e)),
        }
    }

    /// Whether [`Store::get`] would return the record: a damaged record counts as missing.
    /// Whether a record file exists, without reading or checking it.
    pub fn exists(&self, space: Space, id: &str) -> bool {
        self.path(space, id).is_file()
    }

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
