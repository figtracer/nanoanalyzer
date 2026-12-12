//! Content-addressed file store. Records are immutable, so a write is a tmp file plus rename,
//! and concurrent writers of one key write identical bytes.

use std::{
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
}

impl Space {
    fn dir(self) -> &'static str {
        match self {
            Space::Outline => "outline",
            Space::Symtree => "symtree",
            Space::Names => "names",
        }
    }
}

pub struct Store {
    root: PathBuf,
}

impl Store {
    /// Opens the store at `root/v<INDEX_VERSION>`.
    pub fn open(root: &Path) -> Store {
        Store {
            root: root.join(format!("v{INDEX_VERSION}")),
        }
    }

    /// `$NANOANALYZER_STORE`, else `~/.nanoanalyzer/store`.
    pub fn default_root() -> io::Result<PathBuf> {
        if let Some(dir) = std::env::var_os("NANOANALYZER_STORE") {
            return Ok(PathBuf::from(dir));
        }
        let home = std::env::var_os("HOME")
            .ok_or_else(|| io::Error::other("neither NANOANALYZER_STORE nor HOME is set"))?;
        Ok(PathBuf::from(home).join(".nanoanalyzer").join("store"))
    }

    fn path(&self, space: Space, id: &str) -> PathBuf {
        let (head, tail) = id.split_at(2.min(id.len()));
        self.root.join(space.dir()).join(head).join(tail)
    }

    pub fn get(&self, space: Space, id: &str) -> io::Result<Option<Vec<u8>>> {
        match fs::read(self.path(space, id)) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn put(&self, space: Space, id: &str, bytes: &[u8]) -> io::Result<()> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let path = self.path(space, id);
        let dir = path.parent().expect("store path has a parent");
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(
            ".tmp-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &path).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }
}
