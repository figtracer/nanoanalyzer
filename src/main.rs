use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use nanoanalyzer::{
    outline::{Item, Kind, UseEdge},
    query::{self, Change, FileStatus},
    source::GitSource,
    store::Store,
    symtree::{Index, hex},
};

const USAGE: &str = "usage: nanoanalyzer [-C <repo>] [--stats] <command> [args]

commands:
  index <rev>                         derive the symbol tree, print its root digest
  outline <rev> <path>                items of one file
  symbols <rev> <query> [--limit N]   items whose name matches (substring, then fuzzy)
  defs <rev> <name> [--from <path>]   definitions of a name, ranked (heuristic)
  refs <rev> <ident>                  files and lines that mention an identifier (syntactic)
  item-diff <from> <to>               items added, removed or changed, by file

The store is $NANOANALYZER_STORE, else ~/.nanoanalyzer/store.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(args) {
        Ok(code) => code,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nanoanalyzer: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut args: Vec<String>) -> io::Result<ExitCode> {
    let mut repo = PathBuf::from(".");
    let mut stats = false;
    let mut limit = 100usize;
    let mut from_file = None;
    let mut rest = Vec::new();
    while !args.is_empty() {
        let a = args.remove(0);
        let mut value = || (!args.is_empty()).then(|| args.remove(0));
        match a.as_str() {
            "-C" => {
                repo = value()
                    .map(PathBuf::from)
                    .ok_or_else(|| usage_err("-C needs a path"))?
            }
            "--stats" => stats = true,
            "--limit" => {
                limit = value()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| usage_err("--limit needs a number"))?
            }
            "--from" => from_file = Some(value().ok_or_else(|| usage_err("--from needs a path"))?),
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(ExitCode::SUCCESS);
            }
            _ => rest.push(a),
        }
    }
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
    let Some((&cmd, cmd_args)) = rest.split_first() else {
        eprintln!("{USAGE}");
        return Ok(ExitCode::from(2));
    };
    let arity = match cmd {
        "index" => 1,
        "outline" | "symbols" | "defs" | "refs" | "item-diff" => 2,
        _ => 0,
    };
    if arity == 0 || cmd_args.len() != arity {
        eprintln!("{USAGE}");
        return Ok(ExitCode::from(2));
    }

    let source = GitSource::open(&repo)?;
    let tree = source.resolve_tree(cmd_args[0])?;
    let mut ix = Index::new(source, Store::open(&Store::default_root()?));
    let root = ix.derive(&tree)?;
    let mut out = io::stdout().lock();

    match cmd {
        "index" => writeln!(out, "{}", hex(&root))?,
        "outline" => {
            let path = cmd_args[1];
            let blob = ix.find_file(&tree, path)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no .rs file `{path}` at {}", cmd_args[0]),
                )
            })?;
            for it in ix.outline(&blob)?.items {
                let indent = "  ".repeat(it.container.len());
                write!(out, "{:>5}  {indent}{}", it.line, it.signature)?;
                if !it.doc.is_empty() {
                    write!(out, "  /// {}", it.doc)?;
                }
                writeln!(out)?;
            }
        }
        "symbols" => {
            let hits = query::symbols(&mut ix, &tree, cmd_args[1])?;
            for h in hits.iter().take(limit) {
                writeln!(out, "{}:{}  {}", h.path, h.item.line, describe(&h.item))?;
            }
            if hits.len() > limit {
                writeln!(out, "# {} more; use --limit", hits.len() - limit)?;
            }
        }
        "defs" => {
            if let Some(f) = &from_file
                && ix.find_file(&tree, f)?.is_none()
            {
                eprintln!(
                    "nanoanalyzer: warning: no .rs file `{f}` at {}; ranking without --from",
                    cmd_args[0]
                );
            }
            let hits = query::defs(&mut ix, &tree, cmd_args[1], from_file.as_deref())?;
            writeln!(
                out,
                "# heuristic: exact-name matches ranked by file, use edges and path"
            )?;
            for h in &hits {
                writeln!(
                    out,
                    "{}:{}  {}  [{}]",
                    h.path,
                    h.item.line,
                    describe(&h.item),
                    h.reason
                )?;
            }
        }
        "refs" => {
            writeln!(
                out,
                "# syntactic candidates: identifier matches, names not resolved"
            )?;
            for h in query::refs(&mut ix, &tree, cmd_args[1])? {
                for (line, text) in &h.lines {
                    writeln!(out, "{}:{line}: {text}", h.path)?;
                }
            }
        }
        "item-diff" => {
            let to = ix.source.resolve_tree(cmd_args[1])?;
            ix.derive(&to)?;
            let diff = query::item_diff(&mut ix, &tree, &to)?;
            let (mut added, mut removed, mut changed) = (0, 0, 0);
            for f in &diff.files {
                match &f.status {
                    FileStatus::Renamed { from, kept: None } => {
                        writeln!(out, "{from} -> {} (renamed)", f.path)?
                    }
                    FileStatus::Renamed {
                        from,
                        kept: Some(kept),
                    } => writeln!(out, "{from} -> {} (renamed, {kept}% items kept)", f.path)?,
                    s => writeln!(out, "{} ({})", f.path, format!("{s:?}").to_lowercase())?,
                }
                for c in &f.changes {
                    match c {
                        Change::Added(it) => {
                            added += 1;
                            writeln!(out, "  + {}", describe(it))?;
                        }
                        Change::Removed(it) => {
                            removed += 1;
                            write!(out, "  - {}", describe(it))?;
                            if f.macros_changed {
                                write!(out, "  (may now be macro-generated)")?;
                            }
                            writeln!(out)?;
                        }
                        Change::Changed {
                            old,
                            new,
                            signature,
                            body,
                            attrs,
                        } => {
                            changed += 1;
                            let what: Vec<&str> = [
                                (*signature, "signature"),
                                (*body, "body"),
                                (*attrs, "attrs"),
                            ]
                            .into_iter()
                            .filter_map(|(on, s)| on.then_some(s))
                            .collect();
                            write!(out, "  ~ {} [{}]", label(new), what.join(", "))?;
                            if *signature {
                                write!(out, "  `{}` -> `{}`", old.signature, new.signature)?;
                            }
                            writeln!(out, "  :{}", new.line)?;
                        }
                        Change::UseAdded(u) => writeln!(out, "  + use {}", use_text(u))?,
                        Change::UseRemoved(u) => writeln!(out, "  - use {}", use_text(u))?,
                        Change::TopLevelAdded(t) => {
                            added += 1;
                            writeln!(out, "  + toplevel {}  :{}", t.label, t.line)?;
                        }
                        Change::TopLevelRemoved(t) => {
                            removed += 1;
                            writeln!(out, "  - toplevel {}  :{}", t.label, t.line)?;
                        }
                        Change::TopLevelChanged { new, .. } => {
                            changed += 1;
                            writeln!(out, "  ~ toplevel {}  :{}", new.label, new.line)?;
                        }
                    }
                }
                if f.uses > 0 {
                    let sign = if f.status == FileStatus::Removed {
                        '-'
                    } else {
                        '+'
                    };
                    writeln!(out, "  {sign} {} use edges", f.uses)?;
                }
            }
            writeln!(
                out,
                "# {} files: {added} added, {removed} removed, {changed} changed items",
                diff.files.len()
            )?;
            if stats {
                eprintln!(
                    "diff: nodes read {}, outlines read {}",
                    diff.nodes_read, diff.outlines_read
                );
            }
        }
        _ => unreachable!("arity checked"),
    }
    if stats {
        let s = ix.stats;
        eprintln!(
            "derive: blobs parsed {}, reused {}; nodes built {}, reused {}",
            s.blobs_parsed, s.blobs_reused, s.nodes_built, s.nodes_reused
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn describe(it: &Item) -> String {
    format!("{}  {}", label(it), it.signature)
}

/// Kind and qualified name. An impl's name already starts with `impl`.
fn label(it: &Item) -> String {
    match it.kind {
        Kind::Impl => it.qualified_name(),
        k => format!("{} {}", k.as_str(), it.qualified_name()),
    }
}

fn use_text(u: &UseEdge) -> String {
    let mut s = u.path.clone();
    if u.glob {
        s.push_str("::*");
    }
    if let Some(a) = &u.alias {
        s.push_str(" as ");
        s.push_str(a);
    }
    if !u.container.is_empty() {
        s.push_str(&format!("  (in {})", u.container.join("::")));
    }
    s
}

fn usage_err(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_string())
}
