//! nanoanalyzer's parser (ra_ap_syntax) against nanorust-syntax on the files under the given
//! roots (see docs/reuse.md). Default: speed, failures and item counts. With one env var set:
//! BROKEN (broken-code tolerance), LEXDIFF (token streams), KINDS (items per kind),
//! EXPAND (macro_rules expansion), SIZES (token and node counts), LEXES (lexes per outline). V=1 lists parse failures.
//!
//! cargo run --release --manifest-path bench/reuse/Cargo.toml -- <dir>...
use nanorust_syntax::{Edition, File, identity};
use std::time::{Duration, Instant};

fn files(root: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(root).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            files(&p, out)
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p)
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if std::env::var("BROKEN").is_ok() {
        return broken(&args);
    }
    if std::env::var("LEXDIFF").is_ok() {
        return lexdiff(&args);
    }
    if std::env::var("KINDS").is_ok() {
        return kinds(&args);
    }
    if std::env::var("EXPAND").is_ok() {
        return expand_cmp(&args);
    }
    if std::env::var("LEXES").is_ok() {
        return lexes(&args);
    }
    if std::env::var("SIZES").is_ok() {
        return sizes(&args);
    }
    let verbose = std::env::var("V").is_ok();
    for root in &args {
        let mut paths = Vec::new();
        files(std::path::Path::new(root), &mut paths);
        paths.sort();
        let texts: Vec<String> = paths
            .iter()
            .map(|p| String::from_utf8_lossy(&std::fs::read(p).unwrap()).into_owned())
            .collect();
        let bytes: usize = texts.iter().map(|t| t.len()).sum();
        // ra_ap_syntax parse only
        let (mut t_ra, mut ra_err_files) = (Duration::ZERO, 0);
        for t in &texts {
            let s = Instant::now();
            let p = ra_ap_syntax::SourceFile::parse(t, ra_ap_syntax::Edition::Edition2021);
            let n = p.errors().len();
            t_ra += s.elapsed();
            if n > 0 {
                ra_err_files += 1
            }
            drop(p);
        }
        // nanoanalyzer full outline (parse + outline build)
        let mut t_out = Duration::ZERO;
        let mut na_items = Vec::new();
        for t in &texts {
            let s = Instant::now();
            let o = nanoanalyzer::outline::parse_text(t).unwrap();
            t_out += s.elapsed();
            na_items.push(o.items.iter().filter(|i| !i.generated).count());
        }
        // lexers only
        let mut toks = nanorust_syntax::Tokens::default();
        let (mut t_ral, mut t_nrl, mut t_nest, mut nra, mut nnr, mut lexerr_nr, mut lexerr_ra) = (
            Duration::ZERO,
            Duration::ZERO,
            Duration::ZERO,
            0usize,
            0usize,
            0,
            0,
        );
        for t in &texts {
            let s = Instant::now();
            let l = {
                let l = ra_ap_parser::LexedStr::new(ra_ap_parser::Edition::Edition2021, t);
                (l.len(), l.errors().next().is_some())
            };
            t_ral += s.elapsed();
            nra += l.0;
            if l.1 {
                lexerr_ra += 1
            }
            let s = Instant::now();
            nanorust_syntax::lex(t, Edition::E2021, &mut toks);
            t_nrl += s.elapsed();
            nnr += toks.kind.len();
            if !toks.errors.is_empty() {
                lexerr_nr += 1
            }
            let s = Instant::now();
            std::hint::black_box(nanoanalyzer::nesting::nesting(t));
            t_nest += s.elapsed();
        }
        println!(
            "{root}: lex ra {t_ral:?} ({nra} tokens incl trivia, {lexerr_ra} files with errors) | lex nanorust {t_nrl:?} ({nnr} tokens, {lexerr_nr} files with errors) | nanoanalyzer nesting scan {t_nest:?}"
        );
        // nanorust lex+parse
        let mut file = File::default();
        let mut items = Vec::new();
        for ed in [Edition::E2021, Edition::E2024] {
            let (mut t_nr, mut t_id, mut fail, mut lexfail, mut item_eq, mut item_ne) =
                (Duration::ZERO, Duration::ZERO, 0, 0, 0, 0);
            for (i, t) in texts.iter().enumerate() {
                let s = Instant::now();
                let err = file.parse(t, ed);
                t_nr += s.elapsed();
                if let Some(e) = err {
                    fail += 1;
                    if !file.tokens.errors.is_empty() {
                        lexfail += 1
                    }
                    if verbose && ed == Edition::E2021 {
                        let off = file
                            .tokens
                            .start
                            .get(e.token as usize)
                            .copied()
                            .unwrap_or(0) as usize;
                        let line = t[..off.min(t.len())].matches('\n').count() + 1;
                        eprintln!("FAIL {}:{line}: {}", paths[i].display(), e.what);
                    }
                    continue;
                }
                let s = Instant::now();
                identity::items(t, &file.tokens, &file.ast, &mut items);
                t_id += s.elapsed();
                // items minus the File root; nanorust's identity skips fn-body items too
                if items.len() - 1 == na_items[i] {
                    item_eq += 1
                } else {
                    item_ne += 1
                }
            }
            println!(
                "{root} {ed:?}: files {} bytes {} | ra parse {:?} (files with errors {}) | na outline {:?} | nanorust lex+parse {:?} ({:.0} MB/s) fail {} (lex {}) | identity {:?} | item count eq {} ne {}",
                texts.len(),
                bytes,
                t_ra,
                ra_err_files,
                t_out,
                t_nr,
                bytes as f64 / t_nr.as_secs_f64() / 1e6,
                fail,
                lexfail,
                t_id,
                item_eq,
                item_ne
            );
        }
    }
}

/// Broken-code tolerance: for each file, three edits that leave a revision that does not
/// compile (delete one line, cut the file at a line, add a stray `{` line). Counts files where
/// nanorust gives no tree, and the items nanoanalyzer's outline still finds.
pub fn broken(roots: &[String]) {
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n.max(1)
    };
    let mut file = File::default();
    for root in roots {
        let mut paths = Vec::new();
        files(std::path::Path::new(root), &mut paths);
        paths.sort();
        let (mut cases, mut nr_fail, mut na_items_kept, mut na_items_orig) = (0, 0, 0usize, 0usize);
        for p in &paths {
            let t = String::from_utf8_lossy(&std::fs::read(p).unwrap()).into_owned();
            let lines: Vec<&str> = t.split_inclusive('\n').collect();
            if lines.len() < 4 {
                continue;
            }
            let orig = nanoanalyzer::outline::parse_text(&t).unwrap().items.len();
            for kind in 0..3 {
                let at = next(lines.len());
                let s: String = match kind {
                    0 => lines
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != at)
                        .map(|(_, l)| *l)
                        .collect(),
                    1 => lines[..at.max(1)].concat(),
                    _ => {
                        let mut v = lines.clone();
                        v.insert(at, "{\n");
                        v.concat()
                    }
                };
                cases += 1;
                if file.parse(&s, Edition::E2021).is_some() {
                    nr_fail += 1
                }
                na_items_kept += nanoanalyzer::outline::parse_text(&s).unwrap().items.len();
                na_items_orig += orig;
            }
        }
        println!(
            "{root}: broken cases {cases} | nanorust no tree {nr_fail} ({:.1}%) | nanoanalyzer keeps {:.1}% of items",
            100.0 * nr_fail as f64 / cases as f64,
            100.0 * na_items_kept as f64 / na_items_orig as f64
        );
    }
}

fn cat_ra(k: ra_ap_parser::SyntaxKind, text: &str) -> u8 {
    use ra_ap_parser::SyntaxKind::*;
    match k {
        IDENT => {
            if text == "_" {
                9
            } else {
                1
            }
        }
        LIFETIME_IDENT => 2,
        INT_NUMBER | FLOAT_NUMBER | CHAR | BYTE | STRING | BYTE_STRING | C_STRING => 3,
        COMMENT => {
            if text.starts_with("///") && !text.starts_with("////")
                || text.starts_with("//!")
                || (text.starts_with("/**") && !text.starts_with("/***") && text != "/**/")
                || text.starts_with("/*!")
            {
                4
            } else {
                0
            }
        }
        OUTER_DOC_COMMENT | INNER_DOC_COMMENT => 4,
        UNDERSCORE => 9,
        WHITESPACE | SHEBANG | FRONTMATTER => 0,
        ERROR => 8,
        _ if k.is_keyword(ra_ap_parser::Edition::Edition2021) => 9,
        _ if k.is_punct() => 5,
        _ => 7,
    }
}
fn cat_nr(k: T) -> u8 {
    if matches!(k, T::Ident | T::RawIdent) {
        1
    } else if matches!(k, T::Lifetime | T::RawLifetime) {
        2
    } else if k.is_literal() {
        3
    } else if k.is_doc() {
        4
    } else if k.is_punct() {
        5
    } else if k.is_keyword() {
        9
    } else if k == T::Unknown {
        8
    } else {
        7
    }
}
use nanorust_syntax::T;

/// Token streams of both lexers on the same text: boundaries and classes of non-trivia tokens.
pub fn lexdiff(roots: &[String]) {
    let mut seed: u64 = 7;
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n.max(1)
    };
    let mut toks = nanorust_syntax::Tokens::default();
    let (mut same, mut diff, mut shown) = (0, 0, 0);
    let mut classes = std::collections::BTreeMap::new();
    let junk: [&str; 12] = [
        "\"", "'", "/*", "*/", "r#\"", "b'", "#", "{", "}", "'a", "0x", "\\",
    ];
    for root in roots {
        let mut paths = Vec::new();
        files(std::path::Path::new(root), &mut paths);
        paths.sort();
        for p in &paths {
            let orig = String::from_utf8_lossy(&std::fs::read(p).unwrap()).into_owned();
            for variant in 0..4 {
                let t = if variant == 0 {
                    orig.clone()
                } else {
                    let mut at = next(orig.len());
                    while !orig.is_char_boundary(at) {
                        at -= 1
                    }
                    format!("{}{}{}", &orig[..at], junk[next(junk.len())], &orig[at..])
                };
                let l = ra_ap_parser::LexedStr::new(ra_ap_parser::Edition::Edition2021, &t);
                let a: Vec<(usize, usize, u8)> = (0..l.len())
                    .map(|i| {
                        (
                            l.text_range(i).start,
                            l.text_range(i).end,
                            cat_ra(l.kind(i), l.text(i)),
                        )
                    })
                    .filter(|x| x.2 != 0)
                    .collect();
                nanorust_syntax::lex(&t, Edition::E2021, &mut toks);
                let b: Vec<(usize, usize, u8)> = (0..toks.kind.len() - 1)
                    .map(|i| {
                        (
                            toks.start[i] as usize,
                            toks.end[i] as usize,
                            cat_nr(toks.kind[i]),
                        )
                    })
                    .collect();
                if a == b {
                    same += 1
                } else {
                    diff += 1;
                    let i = a
                        .iter()
                        .zip(&b)
                        .position(|(x, y)| x != y)
                        .unwrap_or(a.len().min(b.len()));
                    let class = match (a.get(i), b.get(i)) {
                        (Some(x), Some(y)) if x.0 == y.0 && x.2 == 3 && y.2 == 3 => {
                            format!("quote literal end ({})", &t[x.0..x.0 + 2.min(x.1 - x.0)])
                        }
                        (Some(x), Some(y)) if x.0 == y.0 && x.1 == y.1 => {
                            format!("class ra {} nr {}", x.2, y.2)
                        }
                        (Some(x), Some(y)) => format!(
                            "boundary ra {:?} nr {:?}",
                            &t[x.0..x.1.min(x.0 + 6)],
                            &t[y.0..y.1.min(y.0 + 6)]
                        ),
                        _ => "length".into(),
                    };
                    *classes.entry(class).or_insert(0usize) += 1;
                    if shown < 25 && variant == 0 {
                        shown += 1;
                        let i = a
                            .iter()
                            .zip(&b)
                            .position(|(x, y)| x != y)
                            .unwrap_or(a.len().min(b.len()));
                        let ctx = |v: &Vec<(usize, usize, u8)>| {
                            v.get(i)
                                .map(|x| format!("{:?} {:?}", x, &t[x.0..x.1.min(x.0 + 30)]))
                                .unwrap_or("END".into())
                        };
                        eprintln!(
                            "DIFF {} v{variant} tok {i}: ra {} | nr {} | nr errors {:?}",
                            p.display(),
                            ctx(&a),
                            ctx(&b),
                            toks.errors.first()
                        );
                    }
                }
            }
        }
    }
    println!("lexdiff: same {same} differ {diff}");
    for (c, n) in &classes {
        println!("  {n:5} {c}")
    }
}

/// Per-kind item counts of both, for files where the counts differ.
pub fn kinds(roots: &[String]) {
    let mut file = File::default();
    let mut items = Vec::new();
    let mut tot: std::collections::BTreeMap<String, (i64, i64)> = Default::default();
    for root in roots {
        let mut paths = Vec::new();
        files(std::path::Path::new(root), &mut paths);
        for p in &paths {
            let t = String::from_utf8_lossy(&std::fs::read(p).unwrap()).into_owned();
            if file.parse(&t, Edition::E2021).is_some() {
                continue;
            }
            identity::items(&t, &file.tokens, &file.ast, &mut items);
            for it in &items[1..] {
                tot.entry(format!("{:?}", it.kind)).or_default().1 += 1
            }
            let o = nanoanalyzer::outline::parse_text(&t).unwrap();
            for it in o.items.iter().filter(|i| !i.generated) {
                tot.entry(format!("{:?}", it.kind)).or_default().0 += 1
            }
            tot.entry("toplevel(na)".into()).or_default().0 += o.toplevel.len() as i64;
        }
    }
    for (k, (a, b)) in tot {
        println!("{k:20} nanoanalyzer {a:7} nanorust {b:7}")
    }
}

/// Files that define a `macro_rules!`: items that nanoanalyzer generates from local calls,
/// against nanorust's whole-file expansion (2021, no cfg, no library).
pub fn expand_cmp(roots: &[String]) {
    let mut file = File::default();
    let mut items = Vec::new();
    let (mut files_n, mut ok, mut err_kinds, mut na_gen, mut nr_gen, mut t_nr, mut t_na) = (
        0,
        0,
        std::collections::BTreeMap::<String, usize>::new(),
        0usize,
        0i64,
        Duration::ZERO,
        Duration::ZERO,
    );
    for root in roots {
        let mut paths = Vec::new();
        files(std::path::Path::new(root), &mut paths);
        for p in &paths {
            let t = String::from_utf8_lossy(&std::fs::read(p).unwrap()).into_owned();
            if !t.contains("macro_rules!") {
                continue;
            }
            files_n += 1;
            let s = Instant::now();
            let o = nanoanalyzer::outline::parse_text(&t).unwrap();
            t_na += s.elapsed();
            na_gen += o.generated.len();
            if file.parse(&t, Edition::E2021).is_some() {
                *err_kinds.entry("input does not parse".into()).or_default() += 1;
                continue;
            }
            identity::items(&t, &file.tokens, &file.ast, &mut items);
            let before = items
                .iter()
                .filter(|i| i.kind != nanorust_syntax::N::ItemMacCall)
                .count() as i64;
            let s = Instant::now();
            let r = nanorust_syntax::expand::expand(&t, Edition::E2021);
            t_nr += s.elapsed();
            match r {
                Ok(e) => {
                    ok += 1;
                    if file.parse(&e.source, Edition::E2021).is_none() {
                        identity::items(&e.source, &file.tokens, &file.ast, &mut items);
                        nr_gen += items
                            .iter()
                            .filter(|i| i.kind != nanorust_syntax::N::ItemMacCall)
                            .count() as i64
                            - before;
                    }
                }
                Err(e) => {
                    let k = format!("{e:?}");
                    *err_kinds
                        .entry(k.split(['{', '(']).next().unwrap().trim().to_string())
                        .or_default() += 1
                }
            }
        }
    }
    println!(
        "files with macro_rules {files_n}: nanorust expands {ok} ({t_nr:?}), errors {err_kinds:?}; items: nanoanalyzer generated {na_gen} (outline {t_na:?}), nanorust net new items {nr_gen}"
    );
}

pub fn sizes(roots: &[String]) {
    for root in roots {
        let mut paths = Vec::new();
        files(std::path::Path::new(root), &mut paths);
        let texts: Vec<String> = paths
            .iter()
            .map(|p| String::from_utf8_lossy(&std::fs::read(p).unwrap()).into_owned())
            .collect();
        let src: Vec<(&str, Edition)> =
            texts.iter().map(|t| (t.as_str(), Edition::E2021)).collect();
        let (st, _) = nanorust_syntax::parse_batch(&src, 1);
        let max_file = texts.iter().map(|t| t.len()).max().unwrap();
        println!(
            "{root}: bytes {} tokens {} nodes {} -> SoA {} MB total; largest file {} B",
            st.bytes,
            st.tokens,
            st.nodes,
            (st.tokens * 9 + st.nodes * 13) / 1_000_000,
            max_file
        );
    }
}

/// Lexes of a cold outline (`outline::parse`) per file, from nanoanalyzer's counter.
pub fn lexes(roots: &[String]) {
    for root in roots {
        let mut paths = Vec::new();
        files(std::path::Path::new(root), &mut paths);
        let (mut generated, mut refused) = (0, 0);
        let before = nanoanalyzer::outline::lexes();
        let start = Instant::now();
        for p in &paths {
            match nanoanalyzer::outline::parse(&std::fs::read(p).unwrap()) {
                Ok(o) => generated += o.generated.len(),
                Err(_) => refused += 1,
            }
        }
        let t = start.elapsed();
        println!(
            "{root}: files {} lexes {} (generated items {generated}, refused {refused}) in {t:?}",
            paths.len(),
            nanoanalyzer::outline::lexes() - before
        );
    }
}
