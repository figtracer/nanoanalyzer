//! `coverage import`: line coverage from lcov or `llvm-cov export` JSON, stored per blob, and
//! the coverage of each outline item.
//!
//! A record is keyed by the blob id of the file the coverage was taken of, so it holds for
//! every revision with that blob: a commit that leaves the file alone keeps its coverage, and
//! one that changes it has none until coverage of the new blob is imported. A record holds the
//! count of each instrumented line, and for each test imported by name, the lines it ran.

use std::io::{self, Write};

use crate::{
    cli::{JSON_VERSION, Session},
    codec::{Reader, Writer},
    impact::{Bin, Selection, What},
    json::{self, Value, js},
    outline::{Item, Kind, Outline},
    source::ObjectId,
    store::Space,
};

const MAGIC: &[u8; 4] = b"NACV";
const FORMAT: u8 = 1;

/// The line coverage of one source file, as a report gives it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileLines {
    pub path: String,
    /// `(line, count)` of each instrumented line, sorted by line.
    pub lines: Vec<(u32, u64)>,
}

/// The coverage of one blob.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    /// `(line, count)` of each instrumented line, sorted, summed over the imports without a
    /// test name.
    pub lines: Vec<(u32, u64)>,
    /// Each test imported by name, sorted, with the lines it ran, sorted.
    pub tests: Vec<(String, Vec<u32>)>,
}

impl Record {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.fixed(MAGIC);
        w.u8(FORMAT);
        w.varint(self.lines.len() as u64);
        for &(line, count) in &self.lines {
            w.varint(u64::from(line));
            w.varint(count);
        }
        w.varint(self.tests.len() as u64);
        for (name, lines) in &self.tests {
            w.str(name);
            w.varint(lines.len() as u64);
            for &l in lines {
                w.varint(u64::from(l));
            }
        }
        w.buf
    }

    pub fn decode(buf: &[u8]) -> io::Result<Record> {
        let mut r = Reader::new(buf);
        r.header(MAGIC, FORMAT)?;
        let n = r.count()?;
        let mut lines = Vec::with_capacity(n);
        for _ in 0..n {
            lines.push((r.u32()?, r.varint()?));
        }
        let n = r.count()?;
        let mut tests = Vec::with_capacity(n);
        for _ in 0..n {
            let name = r.str()?;
            let k = r.count()?;
            let covered = (0..k).map(|_| r.u32()).collect::<io::Result<Vec<u32>>>()?;
            tests.push((name, covered));
        }
        r.finish()?;
        let sorted = lines.windows(2).all(|w| w[0].0 < w[1].0)
            && tests.windows(2).all(|w| w[0].0 < w[1].0)
            && tests.iter().all(|t| t.1.windows(2).all(|w| w[0] < w[1]));
        if !sorted {
            return Err(crate::codec::invalid("coverage record is not sorted"));
        }
        Ok(Record { lines, tests })
    }

    /// Adds a report of the file: to the counts if `test` is None, else as that test's lines.
    fn add(&mut self, lines: &[(u32, u64)], test: Option<&str>) {
        match test {
            None => {
                let mut merged: Vec<(u32, u64)> =
                    Vec::with_capacity(self.lines.len() + lines.len());
                let (mut i, mut j) = (0, 0);
                while i < self.lines.len() || j < lines.len() {
                    match (self.lines.get(i), lines.get(j)) {
                        (Some(a), Some(b)) if a.0 == b.0 => {
                            merged.push((a.0, a.1.saturating_add(b.1)));
                            (i, j) = (i + 1, j + 1);
                        }
                        (Some(a), Some(b)) if a.0 < b.0 => {
                            merged.push(*a);
                            i += 1;
                        }
                        (Some(a), None) => {
                            merged.push(*a);
                            i += 1;
                        }
                        (_, Some(b)) => {
                            merged.push(*b);
                            j += 1;
                        }
                        (None, None) => unreachable!("one is left"),
                    }
                }
                self.lines = merged;
            }
            Some(name) => {
                let covered: Vec<u32> = lines.iter().filter(|l| l.1 > 0).map(|l| l.0).collect();
                match self.tests.binary_search_by(|t| t.0.as_str().cmp(name)) {
                    Ok(k) => self.tests[k].1 = covered,
                    Err(k) => self.tests.insert(k, (name.to_string(), covered)),
                }
            }
        }
    }
}

/// Parses a report: `llvm-cov export` JSON if it starts with `{`, else lcov.
pub fn parse(text: &str) -> io::Result<Vec<FileLines>> {
    match text.trim_start().starts_with('{') {
        true => parse_llvm_json(text),
        false => Ok(parse_lcov(text)),
    }
}

/// The `SF` and `DA` lines of an lcov report.
pub fn parse_lcov(text: &str) -> Vec<FileLines> {
    let mut out = Vec::new();
    let mut file: Option<FileLines> = None;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("SF:") {
            file = Some(FileLines {
                path: path.trim().to_string(),
                lines: Vec::new(),
            });
        } else if let Some(da) = line.strip_prefix("DA:") {
            let mut f = da.split(',');
            let (Some(l), Some(c)) = (f.next(), f.next()) else {
                continue;
            };
            if let (Ok(l), Ok(c), Some(file)) = (l.trim().parse(), c.trim().parse(), file.as_mut())
            {
                file.lines.push((l, c));
            }
        } else if line.trim() == "end_of_record"
            && let Some(mut f) = file.take()
        {
            f.lines.sort_unstable();
            f.lines.dedup_by(|b, a| {
                // A line reported twice: the counts add up, as lcov's merge does.
                let same = a.0 == b.0;
                if same {
                    a.1 = a.1.saturating_add(b.1);
                }
                same
            });
            out.push(f);
        }
    }
    out
}

/// The line coverage of `llvm-cov export` JSON, from each file's segments as llvm-cov's
/// `LineCoverageStats` derives it (the same lines that `llvm-cov export -format=lcov` writes).
pub fn parse_llvm_json(text: &str) -> io::Result<Vec<FileLines>> {
    let bad = |m: &str| crate::codec::invalid(&format!("llvm-cov JSON: {m}"));
    let root = json::parse(text).map_err(|e| bad(&e))?;
    let Some(Value::Array(data)) = root.get("data") else {
        return Err(bad("no `data` array"));
    };
    let mut out = Vec::new();
    for export in data {
        let Some(Value::Array(files)) = export.get("files") else {
            continue;
        };
        for f in files {
            let path = f
                .get("filename")
                .and_then(Value::as_str)
                .ok_or_else(|| bad("a file without `filename`"))?;
            let Some(Value::Array(segments)) = f.get("segments") else {
                continue;
            };
            let mut segs = Vec::with_capacity(segments.len());
            for s in segments {
                let Value::Array(v) = s else {
                    return Err(bad("a segment is not an array"));
                };
                let num = |k: usize| v.get(k).and_then(Value::as_u64);
                let flag = |k: usize| matches!(v.get(k), Some(Value::Bool(true)));
                let (Some(line), Some(count)) = (num(0), num(2)) else {
                    return Err(bad("a segment without a line or count"));
                };
                segs.push(Segment {
                    line: line as u32,
                    count,
                    has_count: flag(3),
                    entry: flag(4),
                    gap: flag(5),
                });
            }
            out.push(FileLines {
                path: path.to_string(),
                lines: line_stats(&segs),
            });
        }
    }
    Ok(out)
}

/// One segment of `llvm-cov export`: `[line, col, count, has_count, is_region_entry, is_gap]`.
struct Segment {
    line: u32,
    count: u64,
    has_count: bool,
    entry: bool,
    gap: bool,
}

/// The `(line, count)` of each mapped line, as llvm-cov's `LineCoverageIterator`.
fn line_stats(segs: &[Segment]) -> Vec<(u32, u64)> {
    let mut out = Vec::new();
    let (Some(first), Some(last)) = (segs.first(), segs.last()) else {
        return out;
    };
    let start = |s: &Segment| !s.gap && s.has_count && s.entry;
    let mut wrapped: Option<&Segment> = None;
    let mut k = 0;
    for line in first.line..=last.line {
        let from = k;
        while k < segs.len() && segs[k].line == line {
            k += 1;
        }
        let on = &segs[from..k];
        let starts = on.iter().filter(|s| start(s)).count();
        let skipped = on.first().is_some_and(|s| !s.has_count && s.entry);
        let mapped = !skipped && (wrapped.is_some_and(|w| w.has_count) || starts > 0);
        if mapped {
            let mut count = wrapped.map_or(0, |w| w.count);
            if starts > 0 {
                for s in on.iter().filter(|s| start(s)) {
                    count = count.max(s.count);
                }
            }
            out.push((line, count));
        }
        if let Some(s) = on.last() {
            wrapped = Some(s);
        }
    }
    out
}

/// What an import did.
#[derive(Clone, Debug, Default)]
pub struct Imported {
    /// `(path in the report, path in the tree, blob)` of each file it stored.
    pub files: Vec<(String, String, String)>,
    /// Files of the report that the tree does not have.
    pub unmapped: Vec<String>,
}

/// Stores the reports of `texts` against the blobs of `tree`, as `test` if given.
pub fn import(
    s: &mut Session,
    tree: &str,
    texts: &[String],
    test: Option<&str>,
) -> io::Result<Imported> {
    let files = s.ix.files(tree)?;
    let mut paths: Vec<String> = files.iter().map(|f| f.0.clone()).collect();
    paths.sort();
    let root = s.repo.canonicalize().unwrap_or_else(|_| s.repo.clone());
    let root = format!("{}/", root.display());
    let mut out = Imported::default();
    for text in texts {
        for f in parse(text)? {
            let Some(path) = map_path(&f.path, &root, &paths) else {
                out.unmapped.push(f.path);
                continue;
            };
            let k = files
                .iter()
                .position(|f| f.0 == path)
                .expect("listed in the tree");
            let blob = files[k].1.clone();
            let mut rec = match s.ix.store.get(Space::Coverage, &blob)? {
                Some(b) => Record::decode(&b)?,
                None => Record::default(),
            };
            rec.add(&f.lines, test);
            s.ix.store.put(Space::Coverage, &blob, &rec.encode())?;
            out.files.push((f.path, path, blob));
        }
    }
    Ok(out)
}

/// The tree path of a report's path: under the repository root, or else the one `.rs` path of
/// the tree that ends with it after a `/`.
fn map_path(report: &str, root: &str, paths: &[String]) -> Option<String> {
    let rel = report.strip_prefix(root).unwrap_or(report);
    if paths.binary_search_by(|p| p.as_str().cmp(rel)).is_ok() {
        return Some(rel.to_string());
    }
    let mut hits = paths.iter().filter(|p| report.ends_with(&format!("/{p}")));
    let hit = hits.next()?;
    // The longest path that matches, if it is the only one that long.
    let longest = std::iter::once(hit).chain(hits).max_by_key(|p| p.len())?;
    Some(longest.clone())
}

/// The coverage of one item: instrumented lines in its span, those run, and the tests that
/// ran one of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemCoverage {
    pub instrumented: u32,
    pub covered: u32,
    pub tests: Vec<String>,
}

/// Where each line of a text starts: line `n` (from 1) at byte `[n - 1]`.
struct Lines(Vec<usize>);

impl Lines {
    fn of(text: &[u8]) -> Lines {
        let ends = text.iter().enumerate().filter(|(_, b)| **b == b'\n');
        Lines(std::iter::once(0).chain(ends.map(|(i, _)| i + 1)).collect())
    }

    /// The line of a byte offset.
    fn at(&self, byte: u32) -> u32 {
        self.0.partition_point(|&s| s <= byte as usize) as u32
    }

    /// The first and last line of an item.
    fn span(&self, it: &Item) -> (u32, u32) {
        (self.at(it.start), self.at(it.end.saturating_sub(1)))
    }

    fn count(&self) -> u32 {
        self.0.len() as u32
    }
}

/// The items of an outline that coverage is of: all but `use` items. An item's id in a blob
/// is its index here.
fn covered_items(outline: &Outline) -> impl Iterator<Item = &Item> {
    outline.items.iter().filter(|it| it.kind != Kind::Use)
}

/// The coverage of each item of an outline, from its blob's text and record.
pub fn items(text: &[u8], outline: &Outline, rec: &Record) -> Vec<(Item, ItemCoverage)> {
    let lines = Lines::of(text);
    let mut out = Vec::new();
    for it in covered_items(outline) {
        let (from, to) = lines.span(it);
        let lo = rec.lines.partition_point(|l| l.0 < from);
        let hi = rec.lines.partition_point(|l| l.0 <= to);
        let span = &rec.lines[lo..hi];
        let ran = |t: &(String, Vec<u32>)| {
            let k = t.1.partition_point(|&l| l < from);
            t.1.get(k).is_some_and(|&l| l <= to)
        };
        out.push((
            it.clone(),
            ItemCoverage {
                instrumented: span.len() as u32,
                covered: span.iter().filter(|l| l.1 > 0).count() as u32,
                tests: rec
                    .tests
                    .iter()
                    .filter(|t| ran(t))
                    .map(|t| t.0.clone())
                    .collect(),
            },
        ));
    }
    out
}

/// A blob and the coverage of each of its items.
pub type FileCoverage = (String, Vec<(Item, ItemCoverage)>);

/// The coverage of the items of `path` at `tree`, if a record holds its blob.
pub fn of_file(s: &mut Session, tree: &str, path: &str) -> io::Result<Option<FileCoverage>> {
    let Some(blob) = s.ix.find_file(tree, path)? else {
        return Ok(None);
    };
    of_blob(s, &blob, path).map(|o| o.map(|items| (blob, items)))
}

/// The coverage of the items of a blob, if a record holds it.
pub fn of_blob(
    s: &mut Session,
    blob: &str,
    path: &str,
) -> io::Result<Option<Vec<(Item, ItemCoverage)>>> {
    // Coverage is imported, not derived: a blob without it is not a store miss.
    if !s.ix.store.exists(Space::Coverage, blob) {
        return Ok(None);
    }
    let Some(bytes) = s.ix.store.get(Space::Coverage, blob)? else {
        return Ok(None);
    };
    let rec = Record::decode(&bytes)?;
    let text = s.ix.blob(blob)?;
    let outline = s.ix.outline_at(blob, path)?;
    Ok(Some(items(&text, &outline, &rec)))
}

/// `coverage <rev> <path>`: one line per item, `covered/instrumented` and its tests.
pub fn write_report_text(
    out: &mut impl Write,
    rev: &str,
    path: &str,
    found: &Option<FileCoverage>,
) -> io::Result<()> {
    let Some((blob, items)) = found else {
        return writeln!(
            out,
            "# coverage {rev} {path}: no coverage imported for this blob"
        );
    };
    writeln!(
        out,
        "# coverage {rev} {path} (blob {})",
        &blob[..10.min(blob.len())]
    )?;
    for (it, c) in items {
        let indent = "  ".repeat(it.container.len());
        let state = match (c.instrumented, c.covered) {
            (0, _) => "not instrumented",
            (_, 0) => "uncovered",
            (n, k) if n == k => "covered",
            _ => "partly covered",
        };
        let tests = match c.tests.is_empty() {
            true => String::new(),
            false => format!("  tests: {}", c.tests.join(", ")),
        };
        writeln!(
            out,
            "{indent}{} {}  line {}  {}/{} lines  {state}{tests}",
            it.kind.as_str(),
            it.qualified_name(),
            it.line,
            c.covered,
            c.instrumented
        )?;
    }
    Ok(())
}

pub fn write_report_json(
    out: &mut impl Write,
    rev: &str,
    path: &str,
    found: &Option<FileCoverage>,
    text: Option<&[u8]>,
    suite: Option<&[Vec<String>]>,
) -> io::Result<()> {
    write!(
        out,
        "{{\"version\":{JSON_VERSION},\"command\":\"coverage\",\"rev\":{},\"path\":{},\"blob\":{},\"items\":[",
        js(rev),
        js(path),
        found.as_ref().map_or("null".to_string(), |f| js(&f.0))
    )?;
    let lines = Lines::of(text.unwrap_or_default());
    if let Some((_, items)) = found {
        for (k, (it, c)) in items.iter().enumerate() {
            if k > 0 {
                write!(out, ",")?;
            }
            let tests: Vec<String> = c.tests.iter().map(|t| js(t)).collect();
            let suite = match suite.and_then(|x| x.get(k)) {
                Some(t) => format!(
                    ",\"suite_tests\":[{}]",
                    t.iter().map(|t| js(t)).collect::<Vec<_>>().join(",")
                ),
                None => String::new(),
            };
            write!(
                out,
                "{{\"name\":{},\"kind\":{},\"line\":{},\"first\":{},\"last\":{},\"instrumented\":{},\"covered\":{},\"tests\":[{}]{suite}}}",
                js(&it.qualified_name()),
                js(it.kind.as_str()),
                it.line,
                lines.span(it).0,
                lines.span(it).1,
                c.instrumented,
                c.covered,
                tests.join(",")
            )?;
        }
    }
    writeln!(out, "]}}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lcov_lines() {
        let text = "TN:\nSF:/r/src/lib.rs\nDA:2,1\nDA:1,0\nDA:2,3\nend_of_record\n";
        let f = parse_lcov(text);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].lines, [(1, 0), (2, 4)]);
    }

    /// A function on lines 1 to 4 run once, whose line 3 is a branch never taken, and a gap
    /// on line 5: as `llvm-cov export -format=lcov` reports it.
    #[test]
    fn llvm_segments() {
        let seg = |line, count, has_count, entry, gap| Segment {
            line,
            count,
            has_count,
            entry,
            gap,
        };
        let segs = [
            seg(1, 1, true, true, false),
            seg(3, 0, true, true, false),
            seg(3, 1, true, false, false),
            seg(4, 1, true, false, false),
            seg(5, 0, true, true, true),
            seg(6, 0, false, false, false),
        ];
        assert_eq!(
            line_stats(&segs),
            [(1, 1), (2, 1), (3, 1), (4, 1), (5, 1), (6, 0)]
        );
    }

    #[test]
    fn item_bits_round_trip() {
        let mut b = ItemBits::new(70, 7);
        b.instrumented[1] = 1 << 5;
        let mut row = vec![0u64; 2];
        row[0] = 1 << 3;
        b.add(2, &row);
        row[1] = 1 << 5;
        b.add(9, &row);
        b.add(9, &[1, 0]);
        assert_eq!(b.tests, [2, 9]);
        assert_eq!(b.ran(3), [2, 9]);
        assert_eq!(b.ran(69), [9]);
        assert_eq!(b.ran(0), [9]);
        assert!(b.is_instrumented(69) && !b.is_instrumented(68));
        let bytes = b.encode();
        // Magic, format, items, fingerprint, 9 bytes of bits, count, and two rows.
        assert_eq!(bytes.len(), 4 + 1 + 1 + 8 + 9 + 1 + 2 * (1 + 9));
        assert_eq!(ItemBits::decode(&bytes).unwrap(), b);
        let suite = Suite {
            tests: vec!["a$x".into(), "b$y".into()],
        };
        assert_eq!(Suite::decode(&suite.encode()).unwrap(), suite);
    }

    #[test]
    fn record_round_trip_and_merge() {
        let mut r = Record::default();
        r.add(&[(1, 1), (3, 0)], None);
        r.add(&[(1, 2), (2, 5)], None);
        r.add(&[(2, 1), (3, 0)], Some("t::b"));
        r.add(&[(1, 1)], Some("t::a"));
        assert_eq!(r.lines, [(1, 3), (2, 5), (3, 0)]);
        assert_eq!(
            r.tests,
            [("t::a".into(), vec![1]), ("t::b".into(), vec![2])]
        );
        assert_eq!(Record::decode(&r.encode()).unwrap(), r);
    }
}

/// A changed or removed item of a range, with its coverage at the old revision.
#[derive(Clone, Debug)]
pub struct Changed {
    pub path: String,
    pub item: Item,
    pub coverage: ItemCoverage,
}

/// The items that `from..to` changes or removes whose old blob has coverage. No item-diff
/// runs unless a changed `.rs` file has a record.
pub fn of_range(s: &mut Session, from: &str, to: &str) -> io::Result<Vec<Changed>> {
    let mut paths = Vec::new();
    crate::source::changed_paths(&mut s.ix.source, Some(from), Some(to), "", 0, &mut paths)?;
    let mut any = false;
    for p in paths.iter().filter(|p| p.old && p.path.ends_with(".rs")) {
        if let Some(blob) = s.ix.find_file(from, &p.path)? {
            any |= s.ix.store.exists(Space::Coverage, &blob);
        }
    }
    if !any {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for f in crate::query::item_diff(&mut s.ix, from, to)?.files {
        let Some(blob) = s.ix.find_file(from, &f.path)? else {
            continue;
        };
        let Some(items) = of_blob(s, &blob, &f.path)? else {
            continue;
        };
        for c in &f.changes {
            let old = match c {
                crate::query::Change::Changed { old, .. } | crate::query::Change::Removed(old) => {
                    old
                }
                _ => continue,
            };
            if let Some((it, cov)) = items.iter().find(|(i, _)| i == old) {
                out.push(Changed {
                    path: f.path.clone(),
                    item: it.clone(),
                    coverage: cov.clone(),
                });
            }
        }
    }
    Ok(out)
}

/// The `coverage:` part of `tests`: each changed item, its old coverage and its tests.
pub fn write_changed_text(out: &mut impl Write, changed: &[Changed]) -> io::Result<()> {
    if changed.is_empty() {
        return Ok(());
    }
    writeln!(out, "coverage of the changed items at the old revision:")?;
    for c in changed {
        let v = &c.coverage;
        let state = match (v.instrumented, v.covered) {
            (0, _) => "not instrumented",
            (_, 0) => "uncovered",
            _ => "covered",
        };
        let tests = match v.tests.is_empty() {
            true => String::new(),
            false => format!("; run by {}", v.tests.join(", ")),
        };
        writeln!(
            out,
            "  {state}  {}  {}:{}  {} of {} lines{tests}",
            c.item.qualified_name(),
            c.path,
            c.item.line,
            v.covered,
            v.instrumented
        )?;
    }
    Ok(())
}

const SUITE_MAGIC: &[u8; 4] = b"NACS";
const BITS_MAGIC: &[u8; 4] = b"NACB";

/// The tests of a suite whose per-test coverage was imported at one tree, sorted: a test's id
/// is its index. Kept under the tree's id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Suite {
    pub tests: Vec<String>,
}

impl Suite {
    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.fixed(SUITE_MAGIC);
        w.u8(FORMAT);
        w.strs(&self.tests);
        w.buf
    }

    fn decode(buf: &[u8]) -> io::Result<Suite> {
        let mut r = Reader::new(buf);
        r.header(SUITE_MAGIC, FORMAT)?;
        let tests = r.strs()?;
        r.finish()?;
        if !tests.windows(2).all(|w| w[0] < w[1]) {
            return Err(crate::codec::invalid("suite tests are not sorted"));
        }
        Ok(Suite { tests })
    }
}

/// Which items of one blob the tests of a suite ran: for each test that ran one, a bitset over
/// the blob's item ids (see [`covered_items`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemBits {
    pub items: u32,
    /// Of the items' kinds and spans: another outline of the blob has other ids.
    pub fingerprint: u64,
    /// The items with an instrumented line.
    pub instrumented: Vec<u64>,
    /// The ids of the tests that ran an item, sorted.
    pub tests: Vec<u32>,
    /// [`ItemBits::words`] words for each test of `tests`.
    pub bits: Vec<u64>,
}

impl ItemBits {
    fn new(items: u32, fingerprint: u64) -> ItemBits {
        ItemBits {
            items,
            fingerprint,
            instrumented: vec![0; words(items)],
            ..ItemBits::default()
        }
    }

    /// The tests that ran item `k`.
    pub fn ran(&self, k: u32) -> Vec<u32> {
        let (w, bit) = (k as usize / 64, 1u64 << (k % 64));
        let n = words(self.items);
        let rows = self.bits.chunks_exact(n.max(1));
        let hit = rows.zip(&self.tests).filter(|(row, _)| row[w] & bit != 0);
        hit.map(|(_, &t)| t).collect()
    }

    pub fn is_instrumented(&self, k: u32) -> bool {
        self.instrumented[k as usize / 64] >> (k % 64) & 1 != 0
    }

    /// Adds what test `id` ran, after the tests before it: a test reported twice is merged.
    fn add(&mut self, id: u32, row: &[u64]) {
        let n = row.len();
        match self.tests.last() {
            Some(&last) if last == id => {
                let at = self.bits.len() - n;
                for (a, b) in self.bits[at..].iter_mut().zip(row) {
                    *a |= b;
                }
            }
            _ => {
                self.tests.push(id);
                self.bits.extend_from_slice(row);
            }
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.fixed(BITS_MAGIC);
        w.u8(FORMAT);
        w.varint(u64::from(self.items));
        w.fixed(&self.fingerprint.to_le_bytes());
        let bytes = (self.items as usize).div_ceil(8);
        put_bits(&mut w, &self.instrumented, bytes);
        w.varint(self.tests.len() as u64);
        let mut prev = 0;
        let rows = self.bits.chunks_exact(words(self.items).max(1));
        for (&t, row) in self.tests.iter().zip(rows) {
            w.varint(u64::from(t - prev));
            put_bits(&mut w, row, bytes);
            prev = t;
        }
        w.buf
    }

    fn decode(buf: &[u8]) -> io::Result<ItemBits> {
        let mut r = Reader::new(buf);
        r.header(BITS_MAGIC, FORMAT)?;
        let items = r.u32()?;
        let fingerprint = u64::from_le_bytes(r.array()?);
        let mut b = ItemBits::new(items, fingerprint);
        let bytes = (items as usize).div_ceil(8);
        get_bits(&mut r, &mut b.instrumented, bytes)?;
        let n = r.count()?;
        let mut row = vec![0; words(items)];
        let mut prev = 0u32;
        for k in 0..n {
            let t = prev
                .checked_add(r.u32()?)
                .filter(|&t| k == 0 || t > prev)
                .ok_or_else(|| crate::codec::invalid("suite test ids are not sorted"))?;
            get_bits(&mut r, &mut row, bytes)?;
            b.tests.push(t);
            b.bits.extend_from_slice(&row);
            prev = t;
        }
        r.finish()?;
        Ok(b)
    }
}

/// The 64-bit words of a bitset of `items` bits.
fn words(items: u32) -> usize {
    (items as usize).div_ceil(64)
}

/// The first `bytes` bytes of a bitset, little-endian.
fn put_bits(w: &mut Writer, words: &[u64], bytes: usize) {
    let all = words.iter().flat_map(|x| x.to_le_bytes());
    w.buf.extend(all.take(bytes));
}

fn get_bits(r: &mut Reader, words: &mut [u64], bytes: usize) -> io::Result<()> {
    words.fill(0);
    for (i, &b) in r.fixed(bytes)?.iter().enumerate() {
        words[i / 8] |= u64::from(b) << (8 * (i % 8));
    }
    Ok(())
}

/// Of the kinds and spans of a blob's items: equal outlines give equal item ids.
fn fingerprint(outline: &Outline) -> u64 {
    let mut h = blake3::Hasher::new();
    for it in covered_items(outline) {
        h.update(it.kind.as_str().as_bytes());
        h.update(&it.start.to_le_bytes());
        h.update(&it.end.to_le_bytes());
    }
    u64::from_le_bytes(h.finalize().as_bytes()[..8].try_into().expect("8 bytes"))
}

/// The key of the item bits of `blob` in the suite of `tree`.
fn bits_key(tree: &str, blob: &str) -> String {
    blake3::hash(format!("{tree}:{blob}").as_bytes())
        .to_hex()
        .to_string()
}

/// What a suite import did, with what it read and stored.
#[derive(Clone, Debug, Default)]
pub struct SuiteImported {
    pub tests: usize,
    /// The bytes of the reports read.
    pub report_bytes: u64,
    /// Files of the reports that map to the tree, over all tests.
    pub files: u64,
    pub blobs: usize,
    /// `(test, blob)` bitsets stored.
    pub rows: u64,
    /// The bytes of the records stored, the suite's list of tests included.
    pub record_bytes: u64,
    /// Distinct report paths that the tree does not have.
    pub unmapped: Vec<String>,
    /// Tree paths whose report has a line past the end of the blob: not stored.
    pub mismatched: Vec<String>,
}

/// One blob's coverage while a suite is imported.
struct Pending {
    blob: ObjectId,
    path: String,
    /// The first and last line of each item, by id.
    spans: Vec<(u32, u32)>,
    lines: u32,
    bits: ItemBits,
    mismatched: bool,
}

/// Stores the per-test coverage of a suite at `tree`: `list` has each test's name and its
/// report. A test's items are those with a line that the test ran.
pub fn import_suite(
    s: &mut Session,
    tree: &str,
    list: &[(String, String)],
) -> io::Result<SuiteImported> {
    let mut list = list.to_vec();
    list.sort();
    if let Some(w) = list.windows(2).find(|w| w[0].0 == w[1].0) {
        return Err(crate::codec::invalid(&format!(
            "test {} is listed twice",
            w[0].0
        )));
    }
    let mut files = s.ix.files(tree)?;
    files.sort();
    let paths: Vec<String> = files.iter().map(|f| f.0.clone()).collect();
    let root = s.repo.canonicalize().unwrap_or_else(|_| s.repo.clone());
    let root = format!("{}/", root.display());
    let mut out = SuiteImported {
        tests: list.len(),
        ..SuiteImported::default()
    };
    // Sorted by blob.
    let mut pending: Vec<Pending> = Vec::new();
    let mut row: Vec<u64> = Vec::new();
    for (id, (_, report)) in list.iter().enumerate() {
        let text = std::fs::read_to_string(report)
            .map_err(|e| io::Error::new(e.kind(), format!("{report}: {e}")))?;
        out.report_bytes += text.len() as u64;
        for f in parse(&text)? {
            // Only the repository's files: under its root, or a relative path of the tree.
            let rel = f.path.strip_prefix(&root).unwrap_or(&f.path);
            let Ok(k) = paths.binary_search_by(|p| p.as_str().cmp(rel)) else {
                out.unmapped.push(f.path);
                continue;
            };
            let path = paths[k].clone();
            let blob = &files[k].1;
            let at = match pending.binary_search_by(|p| p.blob.as_str().cmp(blob)) {
                Ok(at) => at,
                Err(at) => {
                    let text = s.ix.blob(blob)?;
                    let outline = s.ix.outline_at(blob, &path)?;
                    let lines = Lines::of(&text);
                    let spans: Vec<(u32, u32)> =
                        covered_items(&outline).map(|it| lines.span(it)).collect();
                    let bits = ItemBits::new(spans.len() as u32, fingerprint(&outline));
                    pending.insert(
                        at,
                        Pending {
                            blob: blob.clone(),
                            path,
                            spans,
                            lines: lines.count(),
                            bits,
                            mismatched: false,
                        },
                    );
                    at
                }
            };
            out.files += 1;
            let p = &mut pending[at];
            if f.lines.last().is_some_and(|l| l.0 > p.lines) {
                p.mismatched = true;
                continue;
            }
            let ran: Vec<u32> = f.lines.iter().filter(|l| l.1 > 0).map(|l| l.0).collect();
            row.clear();
            row.resize(words(p.bits.items), 0);
            let mut any = false;
            for (k, &(from, to)) in p.spans.iter().enumerate() {
                let (w, bit) = (k / 64, 1u64 << (k % 64));
                let i = f.lines.partition_point(|l| l.0 < from);
                if f.lines.get(i).is_some_and(|l| l.0 <= to) {
                    p.bits.instrumented[w] |= bit;
                }
                let i = ran.partition_point(|&l| l < from);
                if ran.get(i).is_some_and(|&l| l <= to) {
                    row[w] |= bit;
                    any = true;
                }
            }
            if any {
                p.bits.add(id as u32, &row);
            }
        }
    }
    let suite = Suite {
        tests: list.into_iter().map(|t| t.0).collect(),
    };
    for p in &pending {
        if p.mismatched {
            out.mismatched.push(p.path.clone());
            continue;
        }
        let bytes = p.bits.encode();
        out.rows += p.bits.tests.len() as u64;
        out.record_bytes += bytes.len() as u64;
        s.ix.store
            .put(Space::Suite, &bits_key(tree, &p.blob), &bytes)?;
    }
    out.blobs = pending.len() - out.mismatched.len();
    let bytes = suite.encode();
    out.record_bytes += bytes.len() as u64;
    s.ix.store.put(Space::Suite, tree, &bytes)?;
    out.unmapped.sort();
    out.unmapped.dedup();
    out.mismatched.sort();
    Ok(out)
}

/// For each item of a blob, the tests of the suite at `tree` that ran it, if the suite has
/// coverage of the blob.
pub fn suite_tests(
    s: &mut Session,
    tree: &str,
    blob: &str,
    path: &str,
) -> io::Result<Option<Vec<Vec<String>>>> {
    let Some(bytes) = s.ix.store.get(Space::Suite, tree)? else {
        return Ok(None);
    };
    let view = SuiteView {
        rev: String::new(),
        tree: tree.to_string(),
        suite: Suite::decode(&bytes)?,
    };
    let Some(bits) = view.bits(s, blob)? else {
        return Ok(None);
    };
    if fingerprint(&s.ix.outline_at(blob, path)?) != bits.fingerprint {
        return Ok(None);
    }
    let names = |k: u32| {
        bits.ran(k)
            .iter()
            .map(|&t| view.suite.tests[t as usize].clone())
            .collect()
    };
    Ok(Some((0..bits.items).map(names).collect()))
}

/// The per-test coverage of a suite, as `tests --coverage` reads it.
pub struct SuiteView {
    pub rev: String,
    pub tree: ObjectId,
    pub suite: Suite,
}

impl SuiteView {
    pub fn load(s: &mut Session, rev: &str) -> io::Result<SuiteView> {
        let tree = s.ix.source.resolve_tree(rev)?;
        let Some(bytes) = s.ix.store.get(Space::Suite, &tree)? else {
            let msg = format!(
                "no per-test coverage imported at {rev}: run `coverage import {rev} --suite <list>`"
            );
            return Err(io::Error::new(io::ErrorKind::NotFound, msg));
        };
        let suite = Suite::decode(&bytes)?;
        Ok(SuiteView {
            rev: rev.to_string(),
            tree,
            suite,
        })
    }

    /// The item bits of a blob, if the suite has coverage of it.
    fn bits(&self, s: &mut Session, blob: &str) -> io::Result<Option<ItemBits>> {
        let key = bits_key(&self.tree, blob);
        // Coverage is imported, not derived: a blob without it is not a store miss.
        if !s.ix.store.exists(Space::Suite, &key) {
            return Ok(None);
        }
        let Some(bytes) = s.ix.store.get(Space::Suite, &key)? else {
            return Ok(None);
        };
        ItemBits::decode(&bytes).map(Some)
    }

    /// The tests that ran the old code of `item` at `path` of `tree`, or why the coverage
    /// cannot tell.
    fn ran(
        &self,
        s: &mut Session,
        tree: &str,
        path: &str,
        item: &Item,
    ) -> io::Result<Result<Vec<u32>, &'static str>> {
        let Some(blob) = s.ix.find_file(tree, path)? else {
            return Ok(Err("not in the tree"));
        };
        let Some(bits) = self.bits(s, &blob)? else {
            return Ok(Err("no coverage of this blob of the file"));
        };
        let outline = s.ix.outline_at(&blob, path)?;
        if fingerprint(&outline) != bits.fingerprint {
            return Ok(Err("the file's items differ from the import"));
        }
        let at =
            covered_items(&outline).position(|it| (it.start, it.end) == (item.start, item.end));
        let Some(k) = at.map(|k| k as u32) else {
            return Ok(Err("not an item of the file"));
        };
        if !bits.is_instrumented(k) {
            return Ok(Err("no instrumented line"));
        }
        Ok(Ok(bits.ran(k)))
    }
}

/// Why a test that a pick selects still runs with per-test coverage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kept {
    /// Its package runs as a whole.
    Whole,
    /// A certain chain reaches a change.
    Certain,
    /// A change that coverage cannot rule out reaches it.
    Reached,
    /// It ran the old code of this changed function.
    Ran(String),
    /// The changes between the coverage revision and the base keep it, for this reason.
    Stale(Box<Kept>),
}

impl Kept {
    pub fn text(&self) -> String {
        match self {
            Kept::Whole => "its package runs as a whole".to_string(),
            Kept::Certain => "a certain chain reaches a change".to_string(),
            Kept::Reached => "a change that coverage cannot rule out reaches it".to_string(),
            Kept::Ran(f) => format!("ran {f}"),
            Kept::Stale(k) => format!("since the coverage revision: {}", k.text()),
        }
    }
}

/// What one range's changes say about the tests of a suite.
pub struct Ruling {
    all: bool,
    /// Packages that run as a whole, sorted.
    whole: Vec<String>,
    /// `(package, target, what, certain)` of each pick, in the selection's order.
    picks: Vec<(String, Bin, What, bool)>,
    /// What the changes that coverage cannot rule out reach.
    hard: Vec<(String, Bin, What)>,
    /// Each soft change, and the suite tests that ran its old code or why coverage cannot
    /// tell.
    pub softs: Vec<(String, Result<Vec<u32>, &'static str>)>,
}

impl Ruling {
    /// Rules on a selection's changes with a suite's coverage.
    pub fn of(s: &mut Session, sel: &mut Selection, suite: &SuiteView) -> io::Result<Ruling> {
        let tree = sel.cone.scoped.sides.old.tree.clone();
        let mut softs = Vec::new();
        for soft in sel.cone.scoped.softs.clone() {
            let name = format!("{}: {}", soft.old_path, soft.old.qualified_name());
            let ran = suite.ran(s, &tree, &soft.old_path, &soft.old)?;
            softs.push((name, ran));
        }
        let ruled_out: Vec<bool> = softs.iter().map(|x| x.1.is_ok()).collect();
        let hard = sel.hard(&ruled_out);
        let mut whole: Vec<String> = sel.whole.iter().map(|w| w.package.clone()).collect();
        whole.sort();
        let picks = sel.picks.iter();
        let picks = picks.map(|p| (p.package.clone(), p.bin.clone(), p.what.clone(), p.certain));
        Ok(Ruling {
            all: sel.all.is_some(),
            whole,
            picks: picks.collect(),
            hard,
            softs,
        })
    }

    /// The picks that select the test.
    fn picks_of<'a>(
        &'a self,
        test: &'a SuiteTest,
    ) -> impl Iterator<Item = &'a (String, Bin, What, bool)> {
        self.picks.iter().filter(|p| test.under(&p.0, &p.1, &p.2))
    }

    /// Why the test runs, if the changes can reach it: `None` if they cannot, or if coverage
    /// rules out every change that reaches it.
    fn keep(&self, test: &SuiteTest, id: u32) -> Option<Kept> {
        if self.all || self.whole.binary_search(&test.package).is_ok() {
            return Some(Kept::Whole);
        }
        let mut picks = self.picks_of(test).peekable();
        picks.peek()?;
        if picks.any(|p| p.3) {
            return Some(Kept::Certain);
        }
        if self.hard.iter().any(|h| test.under(&h.0, &h.1, &h.2)) {
            return Some(Kept::Reached);
        }
        let ran = |x: &&(String, Result<Vec<u32>, &str>)| {
            x.1.as_ref().is_ok_and(|t| t.binary_search(&id).is_ok())
        };
        self.softs.iter().find(ran).map(|x| Kept::Ran(x.0.clone()))
    }
}

/// A test of a suite by nextest's name: `<binary id>$<test>`.
struct SuiteTest {
    package: String,
    bin: Bin,
    name: String,
}

impl SuiteTest {
    /// Whether a pick of `what` in `package` and `bin` runs the test.
    fn under(&self, package: &str, bin: &Bin, what: &What) -> bool {
        let me = What::Test(self.name.clone());
        crate::impact::covers(package, bin, what, &self.package, &self.bin, &me)
    }

    /// A binary id is `package` for a library, else `package::target` for a test target and
    /// `package::bin/target`, `package::example/target` or `package::bench/target`.
    fn parse(id: &str) -> Option<SuiteTest> {
        let (binary, name) = id.split_once('$')?;
        let (package, bin) = match binary.split_once("::") {
            None => (binary, Bin::Lib),
            Some((package, target)) => match target.split_once('/') {
                Some(("bin", t)) => (package, Bin::Bin(t.to_string())),
                Some(("example", t)) => (package, Bin::Example(t.to_string())),
                Some(("bench", t)) => (package, Bin::Bench(t.to_string())),
                Some(_) => return None,
                None => (package, Bin::Test(target.to_string())),
            },
        };
        Some(SuiteTest {
            package: package.to_string(),
            bin,
            name: name.to_string(),
        })
    }
}

/// A selection narrowed by per-test coverage.
pub struct Narrowed {
    pub rev: String,
    /// The tests of the suite.
    pub suite_tests: usize,
    /// Each test of the suite that a pick selects, and why it still runs: `None` if dropped.
    pub verdicts: Vec<(String, Option<Kept>)>,
    /// For each pick of the selection, the names of the tests dropped from it.
    pub dropped: Vec<Vec<String>>,
    /// The soft changes of the range, then those since the coverage revision (`true`), each
    /// with why coverage cannot tell, if it cannot.
    pub softs: Vec<(String, bool, Option<&'static str>)>,
}

impl Narrowed {
    /// Drops each test of the suite that a pick selects when coverage rules out every change
    /// that reaches it, in the range and, if the coverage is of another revision than the
    /// base, since that revision (`stale`).
    pub fn of(suite: &SuiteView, range: &Ruling, stale: Option<&Ruling>) -> Narrowed {
        let mut verdicts = Vec::new();
        let mut dropped = vec![Vec::new(); range.picks.len()];
        for (id, name) in suite.suite.tests.iter().enumerate() {
            let Some(test) = SuiteTest::parse(name) else {
                continue;
            };
            if range.picks_of(&test).next().is_none() {
                continue;
            }
            let kept = range.keep(&test, id as u32).or_else(|| {
                let since = stale.and_then(|r| r.keep(&test, id as u32));
                since.map(|k| Kept::Stale(Box::new(k)))
            });
            if kept.is_none() {
                for (i, p) in range.picks.iter().enumerate() {
                    if test.under(&p.0, &p.1, &p.2) {
                        dropped[i].push(test.name.clone());
                    }
                }
            }
            verdicts.push((name.clone(), kept));
        }
        let rulings = [(range, false)].into_iter().chain(stale.map(|r| (r, true)));
        let softs = rulings.flat_map(|(r, since)| r.softs.iter().map(move |x| (x, since)));
        let softs =
            softs.map(|((name, ran), since)| (name.clone(), since, ran.as_ref().err().copied()));
        Narrowed {
            rev: suite.rev.clone(),
            suite_tests: suite.suite.tests.len(),
            verdicts,
            dropped,
            softs: softs.collect(),
        }
    }

    pub fn dropped_tests(&self) -> usize {
        self.verdicts.iter().filter(|v| v.1.is_none()).count()
    }

    /// The `coverage` part of `tests`: the soft changes, then each test kept or dropped.
    pub fn write_text(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(
            out,
            "coverage at {}: {} of {} tests that picks select dropped; the suite has {}",
            self.rev,
            self.dropped_tests(),
            self.verdicts.len(),
            self.suite_tests
        )?;
        for (name, since, why) in &self.softs {
            let since = match since {
                true => " (since the coverage revision)",
                false => "",
            };
            match why {
                None => writeln!(out, "  checked    {name}{since}")?,
                Some(why) => writeln!(out, "  unchecked  {name}{since}: {why}")?,
            }
        }
        for (test, kept) in &self.verdicts {
            match kept {
                None => writeln!(out, "  dropped  {test}: ran none of the changed functions")?,
                Some(k) => writeln!(out, "  kept     {test}: {}", k.text())?,
            }
        }
        Ok(())
    }

    pub fn json(&self) -> String {
        let softs: Vec<String> = self
            .softs
            .iter()
            .map(|(name, since, why)| {
                let why = why.map_or("null".to_string(), js);
                format!(
                    "{{\"change\":{},\"since_coverage\":{since},\"unchecked\":{why}}}",
                    js(name)
                )
            })
            .collect();
        let tests: Vec<String> = self
            .verdicts
            .iter()
            .map(|(test, kept)| {
                let why = kept.as_ref().map_or("null".to_string(), |k| js(&k.text()));
                format!(
                    "{{\"test\":{},\"dropped\":{},\"kept\":{why}}}",
                    js(test),
                    kept.is_none()
                )
            })
            .collect();
        format!(
            "{{\"rev\":{},\"suite_tests\":{},\"selected\":{},\"dropped\":{},\"changes\":[{}],\"tests\":[{}]}}",
            js(&self.rev),
            self.suite_tests,
            self.verdicts.len(),
            self.dropped_tests(),
            softs.join(","),
            tests.join(",")
        )
    }
}
