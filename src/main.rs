#[cfg(unix)]
use std::alloc::{GlobalAlloc, Layout, System};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use nanoanalyzer::{
    outline::{Item, Kind, UseEdge},
    query::{self, Change, FileStatus, ItemDiff},
    source::{GitSource, name_text},
    store::Store,
    symtree::{Index, Reads, Stats, hex},
    worker::{self, Worker},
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

/// The system allocator, except that when an allocation fails the process prints one error line
/// and exits with status 1, where Rust would abort. Under an address-space limit
/// (`ulimit -v`), a command that needs more memory than the limit then fails cleanly. It exits
/// at once, without unwinding or flushing: another thread may hold the lock of stdout.
#[cfg(unix)]
struct ExitOnOom;

#[cfg(unix)]
unsafe extern "C" {
    fn _exit(status: std::ffi::c_int) -> !;
}

#[cfg(unix)]
fn out_of_memory(size: usize) -> ! {
    // A fixed buffer: formatting must not allocate.
    let mut buf = [0u8; 80];
    let mut w = &mut buf[..];
    let _ = writeln!(w, "nanoanalyzer: out of memory (allocating {size} bytes)");
    let n = 80 - w.len();
    let _ = io::stderr().write_all(&buf[..n]);
    // SAFETY: `_exit` ends the process at once; nothing runs after it.
    unsafe { _exit(1) }
}

// SAFETY: each method passes its arguments to `System` unchanged, and returns what it returns
// unless that is null, in which case it does not return.
#[cfg(unix)]
unsafe impl GlobalAlloc for ExitOnOom {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc`'s contract.
        let p = unsafe { System.alloc(layout) };
        if p.is_null() {
            out_of_memory(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc_zeroed`'s contract.
        let p = unsafe { System.alloc_zeroed(layout) };
        if p.is_null() {
            out_of_memory(layout.size());
        }
        p
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller upholds `realloc`'s contract.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if p.is_null() {
            out_of_memory(new_size);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `dealloc`'s contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[cfg(unix)]
#[global_allocator]
static ALLOC: ExitOnOom = ExitOnOom;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
unsafe extern "C" {
    fn mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
}

fn main() -> ExitCode {
    // glibc gives each thread that allocates an arena of its own, and reserves 64 MB of address
    // space for each. The threads here never allocate at the same time, and under an
    // address-space limit (`ulimit -v`) those reservations took the room of the heap. One arena
    // for all threads.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        const M_ARENA_MAX: std::ffi::c_int = -8;
        // SAFETY: `mallopt` only sets a malloc parameter; no other thread runs yet.
        unsafe { mallopt(M_ARENA_MAX, 1) };
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == worker::WORKER_ARG {
        // The parse process (see `worker`). `ra_ap_syntax` frees parse trees on a thread of its
        // own, which it starts when it frees the first one, and it panics if the thread cannot
        // start. Start it now, while the address space is still free, rather than after a large
        // file has taken it.
        drop(ra_ap_syntax::SourceFile::parse(
            "",
            nanoanalyzer::outline::EDITION,
        ));
        return match worker::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("nanoanalyzer: parse process: {e}");
                ExitCode::FAILURE
            }
        };
    }
    // The command runs on a thread with a stack of a fixed size: deriving and querying recurse
    // once per directory level (see `symtree::MAX_TREE_DEPTH`), and the main thread's stack is
    // whatever `ulimit -s` gives.
    let command = std::thread::Builder::new()
        .stack_size(COMMAND_STACK)
        .spawn(move || run(args))
        .map_err(|e| io::Error::new(e.kind(), format!("cannot start the command thread: {e}")));
    let result = command.and_then(|t| t.join().unwrap_or_else(|p| std::panic::resume_unwind(p)));
    match result {
        Ok(code) => code,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nanoanalyzer: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Stack of the thread that runs a command. Deriving and querying recurse once per directory
/// level, up to `symtree::MAX_TREE_DEPTH` (2048) levels, and a query that derives a damaged
/// node again, from a store that an older build wrote without the limit, can stack two such
/// walks. 2048 levels fit in a 2 MB stack in a release build and in 8 MB in a test build, so
/// this holds the two walks 8 and 2 times over.
const COMMAND_STACK: usize = 32 << 20;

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
    ix.parse_in_child(Worker::new());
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
    if std::env::var_os(COUNTERS_ENV).is_some_and(|v| !v.is_empty()) {
        let io = ix.store.io();
        let (objects, object_bytes) = ix.source.objects_read();
        eprintln!(
            "counters: store reads {} ({} bytes), misses {}, writes {} ({} bytes); \
             git objects read {} ({} bytes); parse processes {}",
            io.reads,
            io.read_bytes,
            io.misses,
            io.writes,
            io.write_bytes,
            objects,
            object_bytes,
            ix.parse_processes()
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// With this variable set and not empty, a command that succeeds prints its I/O counters to
/// stderr, after `--stats`. They are deterministic for the same store contents and arguments.
const COUNTERS_ENV: &str = "NANOANALYZER_COUNTERS";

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
                Change::UseChanged { old, new, .. } => {
                    write!(
                        out,
                        "  ~ use {} [{}]",
                        use_text(new),
                        changed_parts(c).join(", ")
                    )?;
                    if old.vis != new.vis {
                        write!(
                            out,
                            "  `{}` -> `{}`",
                            use_signature(old),
                            use_signature(new)
                        )?;
                    }
                    writeln!(out, "  :{}", new.line)?;
                }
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
                        "{{\"op\":\"{}\",\"kind\":\"use\",\"path\":{},\"alias\":{},\"glob\":{},\"container\":{},\"line\":{},\"vis\":{}}}",
                        if matches!(c, Change::UseAdded(_)) { '+' } else { '-' },
                        js(&u.path),
                        u.alias.as_deref().map_or("null".into(), js),
                        u.glob,
                        js_list(&u.container),
                        u.line,
                        js(&u.vis)
                    ),
                    Change::UseChanged { old, new: u, .. } => format!(
                        "{{\"op\":\"~\",\"kind\":\"use\",\"path\":{},\"alias\":{},\"glob\":{},\"container\":{},\"line\":{},\"vis\":{},\"old_vis\":{},\"changed\":{}}}",
                        js(&u.path),
                        u.alias.as_deref().map_or("null".into(), js),
                        u.glob,
                        js_list(&u.container),
                        u.line,
                        js(&u.vis),
                        js(&old.vis),
                        js_list(changed_parts(c))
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
        }
        | Change::UseChanged {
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
    let mut s = use_path(u);
    if !u.container.is_empty() {
        s.push_str(&format!("  (in {})", u.container.join("::")));
    }
    s
}

/// The imported path of a `use` edge: `a::b`, `a::*` or `a::b as c`.
fn use_path(u: &UseEdge) -> String {
    let mut s = u.path.clone();
    if u.glob {
        s.push_str("::*");
    }
    if let Some(a) = &u.alias {
        s.push_str(" as ");
        s.push_str(a);
    }
    s
}

/// A `use` edge as a one-leaf `use` item, with its visibility: `pub use a::b`.
fn use_signature(u: &UseEdge) -> String {
    match u.vis.as_str() {
        "" => format!("use {}", use_path(u)),
        vis => format!("{vis} use {}", use_path(u)),
    }
}

fn usage_err(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_string())
}
