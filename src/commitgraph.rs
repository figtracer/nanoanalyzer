//! Git's commit-graph file and its changed-path Bloom filters, read in place.
//!
//! A history walk reads each commit's parents, tree and time here instead of the commit object,
//! and skips the trees of a commit whose filter says that a path did not change against its
//! first parent. The format is git's `Documentation/gitformat-commit-graph.txt`: one file
//! (`objects/info/commit-graph`) or a chain of layers (`objects/info/commit-graphs/`).

use std::{fs, path::Path};

/// A parent position that means "no parent".
const NO_PARENT: u32 = 0x7000_0000;
/// The high bit of the second parent: the rest indexes the extra edge list.
const EXTRA: u32 = 0x8000_0000;

/// One file of the graph: its bytes and where its chunks start.
struct Layer {
    data: Vec<u8>,
    /// Commits in this layer, and in the layers below it.
    count: u32,
    base: u32,
    oid_fanout: usize,
    oid_lookup: usize,
    commit_data: usize,
    extra_edges: Option<usize>,
    /// `(BIDX, BDAT data after its header)`, if the layer has changed-path filters.
    bloom: Option<(usize, usize)>,
}

/// The commit-graph of a repository: its layers, base first.
pub struct CommitGraph {
    layers: Vec<Layer>,
    hash_len: usize,
    /// The filter settings of BDAT: hash version, hashes per path. Equal in every layer.
    bloom: Option<(u32, u32)>,
}

/// What a commit's filter says of a path against the first parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed {
    /// The path did not change.
    No,
    /// It may have changed, or there is no filter.
    Maybe,
}

/// A commit as the graph has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphCommit {
    pub tree: String,
    pub parents: Vec<String>,
    pub time: i64,
}

impl CommitGraph {
    /// The graph of the repository whose object directory is `objects`, if it has a readable
    /// one. A malformed file is no graph: the walk reads commit objects instead.
    pub fn open(objects: &Path) -> Option<CommitGraph> {
        let info = objects.join("info");
        let chain = info.join("commit-graphs").join("commit-graph-chain");
        let files: Vec<std::path::PathBuf> = match fs::read_to_string(&chain) {
            Ok(text) => text
                .lines()
                .map(|h| {
                    info.join("commit-graphs")
                        .join(format!("graph-{}.graph", h.trim()))
                })
                .collect(),
            Err(_) => vec![info.join("commit-graph")],
        };
        let mut graph = CommitGraph {
            layers: Vec::new(),
            hash_len: 0,
            bloom: None,
        };
        for (k, file) in files.iter().enumerate() {
            let data = fs::read(file).ok()?;
            let base = graph.layers.last().map_or(0, |l| l.base + l.count);
            let (layer, hash_len, bloom) = Layer::parse(data, base).ok()?;
            if k > 0 && (hash_len != graph.hash_len || bloom != graph.bloom) {
                // Layers that disagree: use none of the filters, and the commits of the base.
                graph.bloom = None;
                break;
            }
            graph.hash_len = hash_len;
            graph.bloom = bloom;
            graph.layers.push(layer);
        }
        (!graph.layers.is_empty()).then_some(graph)
    }

    /// The position of a commit, if the graph has it.
    pub fn position(&self, id: &str) -> Option<u32> {
        let raw = unhex(id)?;
        if raw.len() != self.hash_len {
            return None;
        }
        self.layers.iter().find_map(|l| l.find(&raw, self.hash_len))
    }

    /// The commit at position `pos`.
    pub fn commit(&self, pos: u32) -> Option<GraphCommit> {
        let layer = self.layer(pos)?;
        let h = self.hash_len;
        let at = layer.commit_data + (pos - layer.base) as usize * (h + 16);
        let rec = layer.data.get(at..at + h + 16)?;
        let tree = hex(&rec[..h]);
        let p1 = be32(&rec[h..]);
        let p2 = be32(&rec[h + 4..]);
        let high = u64::from(be32(&rec[h + 8..]));
        let low = u64::from(be32(&rec[h + 12..]));
        let time = (((high & 0x3) << 32) | low) as i64;
        let mut parents = Vec::new();
        if p1 != NO_PARENT {
            parents.push(self.id(p1)?);
        }
        if p2 & EXTRA != 0 {
            let edges = layer.extra_edges?;
            let mut k = edges + (p2 & !EXTRA) as usize * 4;
            loop {
                let e = be32(layer.data.get(k..k + 4)?);
                parents.push(self.id(e & !EXTRA)?);
                if e & EXTRA != 0 {
                    break;
                }
                k += 4;
            }
        } else if p2 != NO_PARENT {
            parents.push(self.id(p2)?);
        }
        Some(GraphCommit {
            tree,
            parents,
            time,
        })
    }

    /// Whether `path` may differ between the commit at `pos` and its first parent. Each
    /// leading directory of the path is a key too: a change below one adds it.
    pub fn changed(&self, pos: u32, path: &str) -> Changed {
        let Some((version, hashes)) = self.bloom else {
            return Changed::Maybe;
        };
        // Version 1 hashed bytes above 0x7f as signed: its filters are not read for them.
        if version == 1 && !path.is_ascii() {
            return Changed::Maybe;
        }
        let Some(layer) = self.layer(pos) else {
            return Changed::Maybe;
        };
        let Some((index, data)) = layer.bloom else {
            return Changed::Maybe;
        };
        let k = (pos - layer.base) as usize;
        let end = |k: usize| layer.data.get(index + k * 4..index + k * 4 + 4).map(be32);
        let (Some(to), Some(from)) = (end(k), if k == 0 { Some(0) } else { end(k - 1) }) else {
            return Changed::Maybe;
        };
        let Some(filter) = layer.data.get(data + from as usize..data + to as usize) else {
            return Changed::Maybe;
        };
        if filter.is_empty() {
            return Changed::Maybe;
        }
        let bits = filter.len() as u64 * 8;
        let ends = path.match_indices('/').map(|(i, _)| i).chain([path.len()]);
        for e in ends {
            let key = &path.as_bytes()[..e];
            let (a, b) = (murmur3(0x293a_e76f, key), murmur3(0x7e64_6e2c, key));
            let present = (0..hashes).all(|i| {
                let bit = u64::from(a.wrapping_add(i.wrapping_mul(b))) % bits;
                filter[(bit / 8) as usize] & (1 << (bit % 8)) != 0
            });
            if !present {
                return Changed::No;
            }
        }
        Changed::Maybe
    }

    fn layer(&self, pos: u32) -> Option<&Layer> {
        self.layers
            .iter()
            .find(|l| pos >= l.base && pos < l.base + l.count)
    }

    /// The id of the commit at `pos`.
    fn id(&self, pos: u32) -> Option<String> {
        let layer = self.layer(pos)?;
        let h = self.hash_len;
        let at = layer.oid_lookup + (pos - layer.base) as usize * h;
        layer.data.get(at..at + h).map(hex)
    }
}

impl Layer {
    /// A layer, its hash length and its filter settings.
    #[allow(clippy::type_complexity)]
    fn parse(data: Vec<u8>, base: u32) -> Result<(Layer, usize, Option<(u32, u32)>), ()> {
        if data.len() < 8 || &data[..4] != b"CGPH" || data[4] != 1 {
            return Err(());
        }
        let hash_len = match data[5] {
            1 => 20,
            2 => 32,
            _ => return Err(()),
        };
        let chunks = data[6] as usize;
        let mut table = Vec::with_capacity(chunks);
        for k in 0..chunks {
            let at = 8 + k * 12;
            let id = data.get(at..at + 4).ok_or(())?;
            let off = data.get(at + 4..at + 12).ok_or(())?;
            let off = u64::from_be_bytes(off.try_into().map_err(|_| ())?) as usize;
            if off > data.len() {
                return Err(());
            }
            table.push(([id[0], id[1], id[2], id[3]], off));
        }
        let chunk = |name: &[u8; 4]| table.iter().find(|c| &c.0 == name).map(|c| c.1);
        let (Some(oid_fanout), Some(oid_lookup), Some(commit_data)) =
            (chunk(b"OIDF"), chunk(b"OIDL"), chunk(b"CDAT"))
        else {
            return Err(());
        };
        let count = data
            .get(oid_fanout + 255 * 4..oid_fanout + 256 * 4)
            .ok_or(())?;
        let count = be32(count);
        let size = |at: usize, per: usize| at + count as usize * per <= data.len();
        if !size(oid_lookup, hash_len) || !size(commit_data, hash_len + 16) {
            return Err(());
        }
        let mut settings = None;
        let bloom = match (chunk(b"BIDX"), chunk(b"BDAT")) {
            (Some(index), Some(bdat)) if size(index, 4) && bdat + 12 <= data.len() => {
                let version = be32(&data[bdat..]);
                let hashes = be32(&data[bdat + 4..]);
                if matches!(version, 1 | 2) && hashes > 0 {
                    settings = Some((version, hashes));
                    Some((index, bdat + 12))
                } else {
                    None
                }
            }
            _ => None,
        };
        let layer = Layer {
            count,
            base,
            oid_fanout,
            oid_lookup,
            commit_data,
            extra_edges: chunk(b"EDGE"),
            bloom,
            data,
        };
        Ok((layer, hash_len, settings))
    }

    /// The position of a raw id in this layer.
    fn find(&self, raw: &[u8], hash_len: usize) -> Option<u32> {
        let first = raw[0] as usize;
        let fan = |k: usize| self.data.get(self.oid_fanout + k * 4..).map(be32);
        let lo = if first == 0 { 0 } else { fan(first - 1)? };
        let hi = fan(first)?;
        let (mut lo, mut hi) = (lo as usize, hi as usize);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let at = self.oid_lookup + mid * hash_len;
            match self.data.get(at..at + hash_len)?.cmp(raw) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(self.base + mid as u32),
            }
        }
        None
    }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn hex(b: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push(DIGITS[(x >> 4) as usize] as char);
        s.push(DIGITS[(x & 15) as usize] as char);
    }
    s
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    s.as_bytes()
        .chunks(2)
        .map(|p| Some(digit(p[0])? << 4 | digit(p[1])?))
        .collect()
}

/// 32-bit MurmurHash3, as git's `murmur3_seeded_v2`.
fn murmur3(seed: u32, data: &[u8]) -> u32 {
    const C1: u32 = 0xcc9e_2d51;
    const C2: u32 = 0x1b87_3593;
    let mut h = seed;
    let (blocks, tail) = data.as_chunks::<4>();
    for b in blocks {
        let mut k = u32::from_le_bytes(*b);
        k = k.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        h ^= k;
        h = h.rotate_left(13).wrapping_mul(5).wrapping_add(0xe654_6b64);
    }
    let mut k = 0u32;
    for (i, &b) in tail.iter().enumerate() {
        k ^= u32::from(b) << (8 * i);
    }
    if !tail.is_empty() {
        k = k.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        h ^= k;
    }
    h ^= data.len() as u32;
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Git's test vectors for `murmur3_seeded_v2` (t0095-bloom.sh).
    #[test]
    fn murmur3_matches_git() {
        assert_eq!(murmur3(0, b""), 0x0000_0000);
        assert_eq!(murmur3(1, b""), 0x514e_28b7);
        assert_eq!(murmur3(0, b"Hello world!"), 0x627b_0c2c);
        assert_eq!(
            murmur3(0, b"The quick brown fox jumps over the lazy dog"),
            0x2e4f_f723
        );
    }
}
