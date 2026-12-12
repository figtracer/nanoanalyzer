//! Merkle symbol tree: one node per directory, stored by tree id. A node lists the `.rs` files
//! and the non-empty subdirectories with their digests. A file's digest is the hash of its
//! encoded outline; a directory's digest is the hash of its encoded node.

use std::io;

use crate::{
    codec::{Reader, Writer},
    outline::{self, Outline},
    source::{EntryKind, ObjectId, ObjectSource},
    store::{Space, Store},
};

const MAGIC: &[u8; 4] = b"NAST";
const FORMAT: u8 = 1;

pub type Digest = [u8; 32];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
    pub id: ObjectId,
    pub digest: Digest,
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
            });
        }
        r.finish()?;
        Ok(Node { entries })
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

pub struct Index<S> {
    pub source: S,
    pub store: Store,
    pub stats: Stats,
}

impl<S: ObjectSource> Index<S> {
    pub fn new(source: S, store: Store) -> Self {
        Index {
            source,
            store,
            stats: Stats::default(),
        }
    }

    /// Derives the symbol tree for `tree` and returns its root digest. Only trees and blobs
    /// missing from the store are read and parsed.
    pub fn derive(&mut self, tree: &str) -> io::Result<Digest> {
        if self.source.partial() {
            let mut blobs = Vec::new();
            self.needed_blobs(tree, &mut blobs)?;
            blobs.sort_unstable();
            blobs.dedup();
            self.source.prefetch(tree, &blobs)?;
        }
        Ok(self.derive_tree(tree)?.0)
    }

    /// The `.rs` blobs that deriving `tree` will read: those under trees that are not in the
    /// store and whose outlines are not in the store.
    fn needed_blobs(&mut self, tree: &str, out: &mut Vec<ObjectId>) -> io::Result<()> {
        if self.store.contains(Space::Symtree, tree) {
            return Ok(());
        }
        for e in self.source.tree(tree)? {
            match e.kind {
                EntryKind::Tree => self.needed_blobs(&e.id, out)?,
                EntryKind::Blob
                    if e.name.ends_with(".rs") && !self.store.contains(Space::Outline, &e.id) =>
                {
                    out.push(e.id)
                }
                EntryKind::Blob => {}
            }
        }
        Ok(())
    }

    /// Returns the digest and whether the node has any entries.
    fn derive_tree(&mut self, tree: &str) -> io::Result<(Digest, bool)> {
        if let Some(bytes) = self.store.get(Space::Symtree, tree)? {
            self.stats.nodes_reused += 1;
            let node = Node::decode(&bytes)?;
            return Ok((digest(&bytes), !node.entries.is_empty()));
        }
        let mut node = Node::default();
        for e in self.source.tree(tree)? {
            let digest = match e.kind {
                EntryKind::Tree => match self.derive_tree(&e.id)? {
                    (d, true) => d,
                    (_, false) => continue,
                },
                EntryKind::Blob if e.name.ends_with(".rs") => self.derive_blob(&e.id)?,
                EntryKind::Blob => continue,
            };
            node.entries.push(Entry {
                name: e.name,
                kind: e.kind,
                id: e.id,
                digest,
            });
        }
        let bytes = node.encode();
        self.store.put(Space::Symtree, tree, &bytes)?;
        self.stats.nodes_built += 1;
        Ok((digest(&bytes), !node.entries.is_empty()))
    }

    fn derive_blob(&mut self, blob: &str) -> io::Result<Digest> {
        if let Some(bytes) = self.store.get(Space::Outline, blob)? {
            self.stats.blobs_reused += 1;
            return Ok(digest(&bytes));
        }
        let bytes = outline::parse(&self.source.blob(blob)?).encode();
        self.store.put(Space::Outline, blob, &bytes)?;
        self.stats.blobs_parsed += 1;
        Ok(digest(&bytes))
    }

    pub fn node(&mut self, tree: &str) -> io::Result<Node> {
        if let Some(bytes) = self.store.get(Space::Symtree, tree)? {
            return Node::decode(&bytes);
        }
        self.derive_tree(tree)?;
        let bytes = self
            .store
            .get(Space::Symtree, tree)?
            .ok_or_else(|| io::Error::other("node vanished"))?;
        Node::decode(&bytes)
    }

    pub fn outline(&mut self, blob: &str) -> io::Result<Outline> {
        if self.store.get(Space::Outline, blob)?.is_none() {
            self.derive_blob(blob)?;
        }
        let bytes = self
            .store
            .get(Space::Outline, blob)?
            .ok_or_else(|| io::Error::other("outline vanished"))?;
        Outline::decode(&bytes)
    }

    /// All indexed `.rs` files under `tree` as `(path, blob id)`, in tree order.
    pub fn files(&mut self, tree: &str) -> io::Result<Vec<(String, ObjectId)>> {
        let mut out = Vec::new();
        self.collect_files(tree, "", &mut out)?;
        Ok(out)
    }

    fn collect_files(
        &mut self,
        tree: &str,
        prefix: &str,
        out: &mut Vec<(String, ObjectId)>,
    ) -> io::Result<()> {
        for e in self.node(tree)?.entries {
            let path = join(prefix, &e.name);
            match e.kind {
                EntryKind::Tree => self.collect_files(&e.id, &path, out)?,
                EntryKind::Blob => out.push((path, e.id)),
            }
        }
        Ok(())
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

pub fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

pub fn digest(bytes: &[u8]) -> Digest {
    *blake3::hash(bytes).as_bytes()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
