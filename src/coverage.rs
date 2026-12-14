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
    json::{self, Value, js},
    outline::{Item, Kind, Outline},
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

/// The coverage of each item of an outline, from its blob's text and record.
pub fn items(text: &[u8], outline: &Outline, rec: &Record) -> Vec<(Item, ItemCoverage)> {
    let starts: Vec<usize> = std::iter::once(0)
        .chain(
            text.iter()
                .enumerate()
                .filter(|(_, b)| **b == b'\n')
                .map(|(i, _)| i + 1),
        )
        .collect();
    let line_of = |byte: u32| starts.partition_point(|&s| s <= byte as usize) as u32;
    let mut out = Vec::new();
    for it in outline.items.iter().filter(|it| it.kind != Kind::Use) {
        let (from, to) = (line_of(it.start), line_of(it.end.saturating_sub(1)));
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
) -> io::Result<()> {
    write!(
        out,
        "{{\"version\":{JSON_VERSION},\"command\":\"coverage\",\"rev\":{},\"path\":{},\"blob\":{},\"items\":[",
        js(rev),
        js(path),
        found.as_ref().map_or("null".to_string(), |f| js(&f.0))
    )?;
    let starts: Vec<usize> = text.map_or_else(Vec::new, |t| {
        std::iter::once(0)
            .chain(
                t.iter()
                    .enumerate()
                    .filter(|(_, b)| **b == b'\n')
                    .map(|(i, _)| i + 1),
            )
            .collect()
    });
    let line_of = |byte: u32| starts.partition_point(|&s| s <= byte as usize) as u32;
    if let Some((_, items)) = found {
        for (k, (it, c)) in items.iter().enumerate() {
            if k > 0 {
                write!(out, ",")?;
            }
            let tests: Vec<String> = c.tests.iter().map(|t| js(t)).collect();
            write!(
                out,
                "{{\"name\":{},\"kind\":{},\"line\":{},\"first\":{},\"last\":{},\"instrumented\":{},\"covered\":{},\"tests\":[{}]}}",
                js(&it.qualified_name()),
                js(it.kind.as_str()),
                it.line,
                line_of(it.start),
                line_of(it.end.saturating_sub(1)),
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
