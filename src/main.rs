use std::{
    alloc::Layout,
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use nanoanalyzer::{
    expand::{self, MATCH_STACK},
    outline::{Item, Kind, UseEdge},
    query::{self, Change, FileStatus, ItemDiff},
    source::{GitSource, name_text},
    store::Store,
    symtree::{Index, Reads, Stats, hex},
};

const USAGE: &str =
    "usage: nanoanalyzer [-C <repo>] [--stats] [--format text|json] <command> [args]

commands:
  index <rev>                         derive the symbol tree, print its root digest
  outline <rev> <path>                items of one file
  symbols <rev> <query> [--limit N]   items whose name matches (substring, then fuzzy)
  defs <rev> <name> [--from <path>]   definitions of a name, ranked (heuristic)
  refs <rev> <ident>                  files and lines that mention an identifier (syntactic)
  item-diff <from> <to>               items added, removed or changed, by file

--format json prints one JSON object for index, defs, refs and item-diff.
The store is $NANOANALYZER_STORE, else ~/.nanoanalyzer/store.";

/// Stack sizes for the thread that runs a command, largest first. The parser recurses with the
/// nesting of the code, and the 8 MB main thread overflowed on a file with 10000 nested
/// parentheses. Only the pages that a thread touches are used, but under an address-space limit
/// (`ulimit -v`) a large stack may not fit, so `main` takes the first size for which two such
/// stacks, of this thread and of the one on which `ra_ap_syntax` frees trees, fit with
/// [`SPARE`] left over. If none fits, the command runs on the main thread, with
/// [`MAIN_SPARE`] left over.
const STACKS: [usize; 4] = [1 << 30, 256 << 20, 64 << 20, 16 << 20];

/// Address space that must stay free beside the stacks, for the heap. glibc reserves 64 MB of
/// it for each thread that allocates. Without it, a command aborted on an allocation just
/// above each limit where the stacks fit.
const SPARE: usize = 256 << 20;

/// The stack of the main thread on Linux and macOS, unless `ulimit -s` changes it.
const MAIN_STACK: usize = 8 << 20;

/// Address space that must stay free when the command runs on the main thread, whose heap
/// needs no reserve of its own.
const MAIN_SPARE: usize = 128 << 20;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let stack = STACKS
        .into_iter()
        .find(|&size| fits(&[size, size, SPARE]) && thread_starts(size));
    // On the main thread, the tree thread gets the main thread's stack.
    let (tree, spare) = match stack {
        Some(size) => (size, SPARE),
        None => (MAIN_STACK, MAIN_SPARE),
    };
    let started = stack.is_some() || fits(&[tree, spare]) && thread_starts(tree);
    // The macro matcher gets a thread only if the heap keeps its room beside it.
    expand::set_match_thread(
        started && {
            let mut sizes = vec![tree, MATCH_STACK, spare];
            sizes.extend(stack);
            fits(&sizes)
        },
    );
    if started {
        start_tree_dropper(tree);
    }
    let thread_args = args.clone();
    let spawned = stack.map(|size| {
        std::thread::Builder::new()
            .stack_size(size)
            .spawn(move || run(thread_args))
    });
    let result = match spawned {
        Some(Ok(t)) => t.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
        _ if !started => Err(io::Error::other(
            "too little address space to run (ulimit -v)",
        )),
        _ => run(args),
    };
    match result {
        Ok(code) => code,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nanoanalyzer: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Whether blocks of these sizes fit in the address space at the same time. Each is reserved
/// and released without being touched, as a thread's stack is reserved. Threads would measure
/// more: glibc reserves 64 MB for each new thread that allocates.
fn fits(sizes: &[usize]) -> bool {
    let mut held = Vec::with_capacity(sizes.len());
    for &size in sizes {
        let layout = Layout::from_size_align(size, 4096).expect("valid layout");
        // SAFETY: the layout's size is not zero.
        let p = unsafe { std::alloc::alloc(layout) };
        if p.is_null() {
            break;
        }
        held.push((p, layout));
    }
    let all = held.len() == sizes.len();
    for (p, layout) in held {
        // SAFETY: `p` was allocated above with `layout` and not freed.
        unsafe { std::alloc::dealloc(p, layout) };
    }
    all
}

/// Whether a thread with a stack of `size` starts. It has ended when this returns.
fn thread_starts(size: usize) -> bool {
    std::thread::Builder::new()
        .stack_size(size)
        .spawn(|| ())
        .is_ok_and(|t| t.join().is_ok())
}

/// Starts the thread on which `ra_ap_syntax` frees parse trees, with a stack of `size`, the
/// stack of the command thread. Freeing a tree recurses with its depth, and that thread holds
/// the last reference to a tree that was parsed and used while it slept between batches. On the
/// default 2 MB stack, a file of 5000 nested blocks aborted the command. The library starts the
/// thread when it frees its first tree, with the stack size of `RUST_MIN_STACK`, so that
/// variable is set while a first tree is freed here, and then put back. The library panics if
/// it cannot start the thread, so `main` calls this only after a thread of `size` started.
fn start_tree_dropper(size: usize) {
    let old = std::env::var_os("RUST_MIN_STACK");
    // SAFETY: the thread that `thread_starts` started has ended, so no other thread runs
    // and none reads or writes the environment meanwhile.
    unsafe { std::env::set_var("RUST_MIN_STACK", size.to_string()) };
    drop(ra_ap_syntax::SourceFile::parse(
        "",
        ra_ap_syntax::Edition::Edition2024,
    ));
    // SAFETY: the tree thread now runs, but it only waits for trees and frees them, and does not
    // read the environment.
    unsafe {
        match old {
            Some(v) => std::env::set_var("RUST_MIN_STACK", v),
            None => std::env::remove_var("RUST_MIN_STACK"),
        }
    }
}

/// An argument as text. Bytes that are not UTF-8 become `\xNN`, as in tree entry names.
fn text(arg: OsString) -> String {
    arg.into_string()
        .unwrap_or_else(|arg| name_text(arg.as_encoded_bytes()))
}

fn run(mut args: Vec<OsString>) -> io::Result<ExitCode> {
    let mut repo = PathBuf::from(".");
    let mut stats = false;
    let mut json = false;
    let mut limit = 100usize;
    let mut from_file = None;
    // Each positional argument as text, and as given, for revisions.
    let mut rest = Vec::new();
    let mut raw = Vec::new();
    while !args.is_empty() {
        let a = args.remove(0);
        let mut value = || (!args.is_empty()).then(|| args.remove(0));
        match text(a.clone()).as_str() {
            "-C" => {
                repo = value()
                    .map(PathBuf::from)
                    .ok_or_else(|| usage_err("-C needs a path"))?
            }
            "--stats" => stats = true,
            "--format" => {
                json = match value().map(text).as_deref() {
                    Some("json") => true,
                    Some("text") => false,
                    _ => return Err(usage_err("--format needs `text` or `json`")),
                }
            }
            "--limit" => {
                limit = value()
                    .and_then(|v| text(v).parse().ok())
                    .ok_or_else(|| usage_err("--limit needs a number"))?
            }
            "--from" => {
                from_file = Some(text(
                    value().ok_or_else(|| usage_err("--from needs a path"))?,
                ))
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(ExitCode::SUCCESS);
            }
            arg => {
                rest.push(arg.to_string());
                raw.push(a);
            }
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
    if json && !matches!(cmd, "index" | "defs" | "refs" | "item-diff") {
        return Err(usage_err(&format!(
            "--format json is not supported for {cmd}"
        )));
    }

    let source = GitSource::open(&repo)?;
    let tree = source.resolve_tree(&raw[1])?;
    let mut ix = Index::new(source, Store::open(&Store::default_root()?));
    let root = ix.derive(&tree)?;
    let mut out = io::stdout().lock();

    match cmd {
        "index" if json => writeln!(
            out,
            "{{\"version\":{JSON_VERSION},\"command\":\"index\",\"rev\":{},\"root\":\"{}\",\"stats\":{}}}",
            js(cmd_args[0]),
            hex(&root),
            stats_json(&ix.stats, None)
        )?,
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
            if json {
                let hits: Vec<String> = hits
                    .iter()
                    .map(|h| {
                        format!(
                            "{{\"path\":{},\"line\":{},{},\"signature\":{},\"rank\":{},\"reason\":{}}}",
                            js(&h.path),
                            h.item.line,
                            item_json(&h.item),
                            js(&h.item.signature),
                            h.rank,
                            js(h.reason)
                        )
                    })
                    .collect();
                writeln!(
                    out,
                    "{{\"version\":{JSON_VERSION},\"command\":\"defs\",\"rev\":{},\"name\":{},\"from\":{},\"hits\":[{}],\"stats\":{}}}",
                    js(cmd_args[0]),
                    js(cmd_args[1]),
                    from_file.as_deref().map_or("null".into(), js),
                    hits.join(","),
                    query_stats_json(&ix.stats, &ix.reads)
                )?;
            } else {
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
        }
        "refs" => {
            let hits = query::refs(&mut ix, &tree, cmd_args[1])?;
            if json {
                let files: Vec<String> = hits
                    .iter()
                    .map(|h| {
                        let lines: Vec<String> = h
                            .lines
                            .iter()
                            .map(|(line, text)| {
                                format!("{{\"line\":{line},\"text\":{}}}", js(text))
                            })
                            .collect();
                        format!(
                            "{{\"path\":{},\"lines\":[{}]}}",
                            js(&h.path),
                            lines.join(",")
                        )
                    })
                    .collect();
                writeln!(
                    out,
                    "{{\"version\":{JSON_VERSION},\"command\":\"refs\",\"rev\":{},\"ident\":{},\"files\":[{}],\"stats\":{}}}",
                    js(cmd_args[0]),
                    js(cmd_args[1]),
                    files.join(","),
                    query_stats_json(&ix.stats, &ix.reads)
                )?;
            } else {
                writeln!(
                    out,
                    "# syntactic candidates: identifier matches, names not resolved"
                )?;
                for h in &hits {
                    for (line, text) in &h.lines {
                        writeln!(out, "{}:{line}: {text}", h.path)?;
                    }
                }
            }
        }
        "item-diff" => {
            let to = ix.source.resolve_tree(&raw[2])?;
            ix.derive(&to)?;
            let diff = query::item_diff(&mut ix, &tree, &to)?;
            if json {
                write_item_diff_json(&mut out, cmd_args[0], cmd_args[1], &diff, &ix.stats)?;
            } else {
                write_item_diff_text(&mut out, &diff)?;
            }
            if stats {
                eprintln!(
                    "diff: nodes read {}, outlines read {}",
                    diff.nodes_read, diff.outlines_read
                );
            }
        }
        _ => unreachable!("arity checked"),
    }
    if stats && cmd != "item-diff" && cmd != "index" {
        let r = ix.reads;
        eprintln!(
            "query: nodes read {}, outlines read {}, blobs read {}",
            r.nodes, r.outlines, r.blobs
        );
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

/// Version of the JSON output schema. A change that removes or renames a field, or changes a
/// value's meaning, increments it.
const JSON_VERSION: u32 = 2;

fn write_item_diff_text(out: &mut impl Write, diff: &ItemDiff) -> io::Result<()> {
    for f in &diff.files {
        match &f.status {
            FileStatus::Renamed { from, kept: None } => {
                writeln!(out, "{from} -> {} (renamed)", f.path)?
            }
            FileStatus::Renamed {
                from,
                kept: Some(kept),
            } => writeln!(out, "{from} -> {} (renamed, {kept}% items kept)", f.path)?,
            s => writeln!(out, "{} ({})", f.path, status_str(s))?,
        }
        for c in &f.changes {
            match c {
                Change::Added(it) => writeln!(out, "  + {}{}", describe(it), origin(it))?,
                Change::Removed(it) => {
                    write!(out, "  - {}{}", describe(it), origin(it))?;
                    if f.macros_changed && !it.generated {
                        write!(out, "  (may now be macro-generated)")?;
                    }
                    writeln!(out)?;
                }
                Change::Changed { old, new, .. } => {
                    write!(out, "  ~ {} [{}]", label(new), changed_parts(c).join(", "))?;
                    if old.signature != new.signature {
                        write!(out, "  `{}` -> `{}`", old.signature, new.signature)?;
                    }
                    writeln!(out, "  :{}{}", new.line, origin(new))?;
                }
                Change::Moved { from, old, new, .. } => {
                    write!(out, "  > {}", label(new))?;
                    let parts = changed_parts(c);
                    if !parts.is_empty() {
                        write!(out, " [{}]", parts.join(", "))?;
                    }
                    if old.signature != new.signature {
                        write!(out, "  `{}` -> `{}`", old.signature, new.signature)?;
                    }
                    writeln!(out, "  from {from}  :{}{}", new.line, origin(new))?;
                }
                Change::UseAdded(u) => writeln!(out, "  + use {}", use_text(u))?,
                Change::UseRemoved(u) => writeln!(out, "  - use {}", use_text(u))?,
                Change::TopLevelAdded(t) => writeln!(out, "  + toplevel {}  :{}", t.label, t.line)?,
                Change::TopLevelRemoved(t) => {
                    writeln!(out, "  - toplevel {}  :{}", t.label, t.line)?
                }
                Change::TopLevelChanged { new, .. } => {
                    writeln!(out, "  ~ toplevel {}  :{}", new.label, new.line)?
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
    let (added, removed, changed) = diff.totals();
    let moved = match diff.moved() {
        0 => String::new(),
        n => format!(", {n} moved"),
    };
    writeln!(
        out,
        "# {} files: {added} added, {removed} removed, {changed} changed{moved} items",
        diff.files.len()
    )
}

fn write_item_diff_json(
    out: &mut impl Write,
    from: &str,
    to: &str,
    diff: &ItemDiff,
    stats: &Stats,
) -> io::Result<()> {
    let files: Vec<String> = diff
        .files
        .iter()
        .map(|f| {
            let (renamed_from, kept) = match &f.status {
                FileStatus::Renamed { from, kept } => {
                    (js(from), kept.map_or("null".into(), |k| k.to_string()))
                }
                _ => ("null".into(), "null".into()),
            };
            let changes: Vec<String> = f
                .changes
                .iter()
                .map(|c| match c {
                    Change::Added(it) => format!(
                        "{{\"op\":\"+\",{},\"signature\":{},\"line\":{},\"generated\":{}}}",
                        item_json(it),
                        js(&it.signature),
                        it.line,
                        it.generated
                    ),
                    Change::Removed(it) => format!(
                        "{{\"op\":\"-\",{},\"signature\":{},\"line\":{},\"generated\":{},\"may_be_macro_generated\":{}}}",
                        item_json(it),
                        js(&it.signature),
                        it.line,
                        it.generated,
                        f.macros_changed && !it.generated
                    ),
                    Change::Changed { old, new, .. } => format!(
                        "{{\"op\":\"~\",{},\"old_qualified_name\":{},\"signature\":{},\"old_signature\":{},\"line\":{},\"generated\":{},\"changed\":{}}}",
                        item_json(new),
                        js(&old.qualified_name()),
                        js(&new.signature),
                        js(&old.signature),
                        new.line,
                        new.generated,
                        js_list(changed_parts(c))
                    ),
                    Change::Moved { from, old, new, .. } => format!(
                        "{{\"op\":\">\",{},\"from\":{},\"old_qualified_name\":{},\"signature\":{},\"old_signature\":{},\"line\":{},\"old_line\":{},\"generated\":{},\"changed\":{}}}",
                        item_json(new),
                        js(from),
                        js(&old.qualified_name()),
                        js(&new.signature),
                        js(&old.signature),
                        new.line,
                        old.line,
                        new.generated,
                        js_list(changed_parts(c))
                    ),
                    Change::UseAdded(u) | Change::UseRemoved(u) => format!(
                        "{{\"op\":\"{}\",\"kind\":\"use\",\"path\":{},\"alias\":{},\"glob\":{},\"container\":{},\"line\":{}}}",
                        if matches!(c, Change::UseAdded(_)) { '+' } else { '-' },
                        js(&u.path),
                        u.alias.as_deref().map_or("null".into(), js),
                        u.glob,
                        js_list(&u.container),
                        u.line
                    ),
                    Change::TopLevelAdded(t)
                    | Change::TopLevelRemoved(t)
                    | Change::TopLevelChanged { new: t, .. } => format!(
                        "{{\"op\":\"{}\",\"kind\":\"toplevel\",\"label\":{},\"line\":{}}}",
                        match c {
                            Change::TopLevelAdded(_) => '+',
                            Change::TopLevelRemoved(_) => '-',
                            _ => '~',
                        },
                        js(&t.label),
                        t.line
                    ),
                })
                .collect();
            format!(
                "{{\"path\":{},\"status\":\"{}\",\"renamed_from\":{renamed_from},\"kept\":{kept},\"changes\":[{}],\"use_edges\":{}}}",
                js(&f.path),
                status_str(&f.status),
                changes.join(","),
                f.uses
            )
        })
        .collect();
    let (added, removed, changed) = diff.totals();
    writeln!(
        out,
        "{{\"version\":{JSON_VERSION},\"command\":\"item-diff\",\"from\":{},\"to\":{},\"files\":[{}],\
         \"totals\":{{\"files\":{},\"added\":{added},\"removed\":{removed},\"changed\":{changed},\"moved\":{}}},\"stats\":{}}}",
        js(from),
        js(to),
        files.join(","),
        diff.files.len(),
        diff.moved(),
        stats_json(stats, Some(diff))
    )
}

fn status_str(s: &FileStatus) -> &'static str {
    match s {
        FileStatus::Added => "added",
        FileStatus::Removed => "removed",
        FileStatus::Modified => "modified",
        FileStatus::Renamed { .. } => "renamed",
    }
}

/// The parts of a changed item that differ: `signature`, `body` and `attrs`, in that order.
fn changed_parts(c: &Change) -> Vec<&'static str> {
    let (signature, body, attrs) = match c {
        Change::Changed {
            signature,
            body,
            attrs,
            ..
        } => (signature, body, attrs),
        Change::Moved {
            signature, attrs, ..
        } => (signature, &false, attrs),
        _ => return Vec::new(),
    };
    [
        (*signature, "signature"),
        (*body, "body"),
        (*attrs, "attrs"),
    ]
    .into_iter()
    .filter_map(|(on, s)| on.then_some(s))
    .collect()
}

/// The `kind`, `name`, `qualified_name` and `container` members of an item, without braces.
fn item_json(it: &Item) -> String {
    format!(
        "\"kind\":\"{}\",\"name\":{},\"qualified_name\":{},\"container\":{}",
        it.kind.as_str(),
        js(&it.name),
        js(&it.qualified_name()),
        js_list(&it.container)
    )
}

/// The derivation counters, plus the diff counters when there is a diff.
fn stats_json(s: &Stats, diff: Option<&ItemDiff>) -> String {
    let mut out = format!(
        "{{\"blobs_parsed\":{},\"blobs_reused\":{},\"nodes_built\":{},\"nodes_reused\":{}",
        s.blobs_parsed, s.blobs_reused, s.nodes_built, s.nodes_reused
    );
    if let Some(d) = diff {
        out.push_str(&format!(
            ",\"nodes_read\":{},\"outlines_read\":{}",
            d.nodes_read, d.outlines_read
        ));
    }
    out.push('}');
    out
}

/// The derivation counters plus the query's reads, for `defs` and `refs`.
fn query_stats_json(s: &Stats, r: &Reads) -> String {
    let mut out = stats_json(s, None);
    out.pop();
    out.push_str(&format!(
        ",\"nodes_read\":{},\"outlines_read\":{},\"blobs_read\":{}}}",
        r.nodes, r.outlines, r.blobs
    ));
    out
}

fn js_list<S: AsRef<str>>(v: impl IntoIterator<Item = S>) -> String {
    let items: Vec<String> = v.into_iter().map(|s| js(s.as_ref())).collect();
    format!("[{}]", items.join(","))
}

/// A JSON string literal.
fn js(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Marks an item that a call of a local `macro_rules!` generates.
fn origin(it: &Item) -> &'static str {
    if it.generated {
        "  (from a macro call)"
    } else {
        ""
    }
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
