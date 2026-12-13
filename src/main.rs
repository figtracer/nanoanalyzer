#[cfg(unix)]
use std::alloc::{GlobalAlloc, Layout, System};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use nanoanalyzer::{
    edges::{self, At, Occurrence, Refs},
    outline::{Item, Kind, UseEdge},
    query::{self, Change, FileStatus, ItemDiff},
    resolve::{DefId, Outcome, World},
    source::{GitSource, name_text},
    store::Store,
    swarm::{self, Class, Key, Report, Scope},
    symtree::{FactStats, Index, Reads, Stats, hex},
    worker::{self, Worker},
};

const USAGE: &str =
    "usage: nanoanalyzer [-C <repo>] [--stats] [--format text|json] <command> [args]

commands:
  index <rev>                         derive the symbol tree, print its root digest
  outline <rev> <path>                items of one file
  symbols <rev> <query> [--limit N]   items whose name matches (substring, then fuzzy)
  defs <rev> <name> [--from <path>]   definitions of a name, ranked (heuristic)
  defs <rev> <name> --at <path>:<line>[:<col>]
                                      the definition that the name resolves to there (exact)
  refs <rev> <ident>                  files and lines that mention an identifier (syntactic)
  refs <rev> <item> --resolved        references resolved to each definition (exact)
  callers <rev> <item>                calls resolved to an item (exact, or listed as unknown)
  callees <rev> <item>                calls inside an item, each resolved, external or unknown
  edges <rev>                         every path and method-call site with its resolution
  item-diff <from> <to>               items added, removed or changed, by file
  swarm <base> [<ref>...] [--refs <pattern>]
                                      overlap of branches off a base, and a merge order

An <item> is a name or the end of a path: `run`, `Type::new`, `krate::module::run`.
--format json prints one JSON object for index, defs, refs, callers, callees, item-diff
and swarm.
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
    if let [arg] = args.as_slice()
        && let Some(job) = worker::Job::of_arg(arg)
    {
        // The parse process (see `worker`). `ra_ap_syntax` frees parse trees on a thread of its
        // own, which it starts when it frees the first one, and it panics if the thread cannot
        // start. Start it now, while the address space is still free, rather than after a large
        // file has taken it.
        drop(ra_ap_syntax::SourceFile::parse(
            "",
            nanoanalyzer::outline::EDITION,
        ));
        return match worker::serve(job) {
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
    let mut at = None;
    let mut resolved = false;
    let mut ref_patterns = Vec::new();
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
            "--at" => {
                at =
                    Some(text(value().ok_or_else(|| {
                        usage_err("--at needs <path>:<line>[:<col>]")
                    })?))
            }
            "--resolved" => resolved = true,
            "--refs" => ref_patterns.push(text(
                value().ok_or_else(|| usage_err("--refs needs a pattern"))?,
            )),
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
        "index" | "edges" => 1,
        "outline" | "symbols" | "defs" | "refs" | "item-diff" | "callers" | "callees" => 2,
        _ => 0,
    };
    let arity_ok = match cmd {
        "swarm" => cmd_args.len() + ref_patterns.len() >= 2,
        _ => arity != 0 && cmd_args.len() == arity,
    };
    if !arity_ok || (cmd != "swarm" && !ref_patterns.is_empty()) {
        eprintln!("{USAGE}");
        return Ok(ExitCode::from(2));
    }
    if (at.is_some() && cmd != "defs") || (resolved && cmd != "refs") {
        eprintln!("{USAGE}");
        return Ok(ExitCode::from(2));
    }
    let json_ok = matches!(
        cmd,
        "index" | "defs" | "refs" | "item-diff" | "swarm" | "callers" | "callees"
    );
    if json && !json_ok {
        return Err(usage_err(&format!(
            "--format json is not supported for {cmd}"
        )));
    }

    let source = GitSource::open(&repo)?;
    if cmd == "swarm" {
        let mut refs: Vec<String> = cmd_args[1..].iter().map(|s| s.to_string()).collect();
        for p in &ref_patterns {
            refs.extend(source.refs_matching(p)?);
        }
        if refs.is_empty() {
            return Err(usage_err("swarm: no refs match"));
        }
        let resolved = swarm::Refs {
            base: cmd_args[0].to_string(),
            refs: refs.clone(),
        }
        .resolve(&source)?;
        let mut ix = Index::new(source, Store::open(&Store::default_root()?));
        ix.parse_in_child(Worker::new());
        let trees = GitSource::open(&repo)?;
        let report = resolved
            .diff(&mut ix, |commit| trees.resolve_tree(commit))?
            .join()
            .report();
        let mut out = io::stdout().lock();
        if json {
            write_swarm_json(&mut out, cmd_args[0], &refs, &report, &ix.stats)?;
        } else {
            write_swarm_text(&mut out, &report)?;
        }
        if stats {
            let d = &report.joined.diffed;
            eprintln!(
                "swarm: nodes read {}, outlines read {}, blobs read {}; rows {}, mentions {}",
                d.nodes_read,
                d.outlines_read,
                d.blobs_read,
                d.rows.len(),
                d.mentions.len()
            );
            let s = ix.stats;
            eprintln!(
                "derive: blobs parsed {}, reused {}; nodes built {}, reused {}",
                s.blobs_parsed, s.blobs_reused, s.nodes_built, s.nodes_reused
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    let tree = source.resolve_tree(&raw[1])?;
    let mut ix = Index::new(source, Store::open(&Store::default_root()?));
    ix.parse_in_child(Worker::new());
    // `item-diff` reads the git trees of its two revisions and parses only the files that
    // differ, so it derives no symbol tree.
    // The edge queries read facts, which need no symbol tree either.
    let by_edges = matches!(cmd, "callers" | "callees" | "edges") || at.is_some() || resolved;
    let root = match cmd {
        "item-diff" => None,
        _ if by_edges => None,
        _ => Some(ix.derive(&tree)?),
    };
    let mut out = io::stdout().lock();
    let mut rename_candidates = None;
    if by_edges {
        let world = World::build(&mut ix, &tree)?;
        let query = EdgeQuery {
            cmd,
            rev: cmd_args[0],
            arg: cmd_args.get(1).copied().unwrap_or_default(),
            at: at.as_deref(),
            json,
            facts: ix.fact_stats,
        };
        query.run(&world, &mut out)?;
        if stats {
            let f = ix.fact_stats;
            eprintln!("facts: parsed {}, reused {}", f.parsed, f.reused);
        }
        print_counters(&ix, None);
        return Ok(ExitCode::SUCCESS);
    }

    match cmd {
        "index" if json => writeln!(
            out,
            "{{\"version\":{JSON_VERSION},\"command\":\"index\",\"rev\":{},\"root\":\"{}\",\"stats\":{}}}",
            js(cmd_args[0]),
            hex(&root.expect("index derives")),
            stats_json(&ix.stats, None)
        )?,
        "index" => writeln!(out, "{}", hex(&root.expect("index derives")))?,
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
            rename_candidates = Some(diff.rename_candidates);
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
    print_counters(&ix, rename_candidates);
    Ok(ExitCode::SUCCESS)
}

/// Prints the I/O counters to stderr if [`COUNTERS_ENV`] is set.
fn print_counters(ix: &Index<GitSource>, rename_candidates: Option<u64>) {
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
        if let Some(n) = rename_candidates {
            eprintln!("counters: rename candidates held {n}");
        }
    }
}

/// With this variable set and not empty, a command that succeeds prints its I/O counters to
/// stderr, after `--stats`. They are deterministic for the same store contents and arguments.
const COUNTERS_ENV: &str = "NANOANALYZER_COUNTERS";

/// Version of the JSON output schema. A change that removes or renames a field, or changes a
/// value's meaning, increments it.
const JSON_VERSION: u32 = 2;

/// An edge query: `callers`, `callees`, `edges`, `refs --resolved` or `defs --at`.
struct EdgeQuery<'a> {
    cmd: &'a str,
    rev: &'a str,
    arg: &'a str,
    at: Option<&'a str>,
    json: bool,
    facts: FactStats,
}

impl EdgeQuery<'_> {
    fn run(&self, world: &World, out: &mut impl Write) -> io::Result<()> {
        match self.cmd {
            "edges" => self.edges(world, out),
            "callees" => self.callees(world, out),
            "defs" => self.def_at(world, out),
            _ => self.refs(world, out),
        }
    }

    fn head(&self) -> String {
        format!(
            "{{\"version\":{JSON_VERSION},\"command\":\"{}\",\"rev\":{},\"item\":{}",
            self.cmd,
            js(self.rev),
            js(self.arg)
        )
    }

    fn tail(&self) -> String {
        format!(
            ",\"stats\":{{\"facts_parsed\":{},\"facts_reused\":{}}}}}",
            self.facts.parsed, self.facts.reused
        )
    }

    fn no_item(&self) -> io::Error {
        let msg = format!("no item `{}` at {}", self.arg, self.rev);
        io::Error::new(io::ErrorKind::NotFound, msg)
    }

    /// `callers` and `refs --resolved`.
    fn refs(&self, world: &World, out: &mut impl Write) -> io::Result<()> {
        let calls = self.cmd == "callers";
        let Refs {
            targets,
            unknown,
            external,
        } = edges::refs(world, self.arg, calls);
        if targets.is_empty() {
            return Err(self.no_item());
        }
        let (what, list) = if calls {
            ("calls", "callers")
        } else {
            ("references", "refs")
        };
        if self.json {
            let targets: Vec<String> = targets
                .iter()
                .map(|(id, refs)| {
                    let refs: Vec<String> = refs
                        .iter()
                        .map(|(at, via)| {
                            let from = owner_path(world, at).map_or("null".into(), |p| js(&p));
                            format!(
                                "{{{},\"from\":{from},\"via\":\"{}\"}}",
                                at_json(world, at),
                                via.as_str()
                            )
                        })
                        .collect();
                    format!(
                        "{{{},\"{list}\":[{}]}}",
                        def_json(world, *id),
                        refs.join(",")
                    )
                })
                .collect();
            let unknown: Vec<String> = unknown
                .iter()
                .map(|(at, r)| format!("{{{},\"reason\":{}}}", at_json(world, at), js(r.as_str())))
                .collect();
            return writeln!(
                out,
                "{},\"exact\":true,\"targets\":[{}],\"unknown\":[{}],\"external\":{external}{}",
                self.head(),
                targets.join(","),
                unknown.join(","),
                self.tail()
            );
        }
        writeln!(
            out,
            "# exact: {what} resolved through mod, use, pub use and declared receiver types"
        )?;
        for (id, refs) in &targets {
            writeln!(out, "{}", def_text(world, *id))?;
            for (at, via) in refs {
                let from = owner_path(world, at).unwrap_or_default();
                let via = match via {
                    edges::Via::Dispatch => "  [dispatch]",
                    edges::Via::Impl => "  [impl]",
                    _ => "",
                };
                let line = format!("  {}  {from}{via}", at_text(world, at));
                writeln!(out, "{}", line.trim_end())?;
            }
        }
        if !unknown.is_empty() {
            writeln!(
                out,
                "# unknown: {} {what} of that name have no exact answer",
                unknown.len()
            )?;
            for (at, r) in &unknown {
                writeln!(out, "  {}  {}", at_text(world, at), r.as_str())?;
            }
        }
        Ok(())
    }

    fn callees(&self, world: &World, out: &mut impl Write) -> io::Result<()> {
        let targets = edges::callees(world, self.arg);
        if targets.is_empty() {
            return Err(self.no_item());
        }
        if self.json {
            let targets: Vec<String> = targets
                .iter()
                .map(|(id, calls)| {
                    let path = &world.files()[id.file as usize].path;
                    let calls: Vec<String> = calls
                        .iter()
                        .map(|c| {
                            format!(
                                "{{\"path\":{},\"line\":{},\"col\":{},\"text\":{},{}}}",
                                js(path),
                                c.line,
                                c.col + 1,
                                js(&c.text),
                                outcome_json(world, c.outcome)
                            )
                        })
                        .collect();
                    format!(
                        "{{{},\"callees\":[{}]}}",
                        def_json(world, *id),
                        calls.join(",")
                    )
                })
                .collect();
            return writeln!(
                out,
                "{},\"exact\":true,\"targets\":[{}]{}",
                self.head(),
                targets.join(","),
                self.tail()
            );
        }
        writeln!(
            out,
            "# exact: each call is resolved, external, or unknown with the reason"
        )?;
        for (id, calls) in &targets {
            writeln!(out, "{}", def_text(world, *id))?;
            for c in calls {
                writeln!(
                    out,
                    "  {}:{}  {}  {}",
                    c.line,
                    c.col + 1,
                    c.text,
                    outcome_text(world, c.outcome)
                )?;
            }
        }
        Ok(())
    }

    /// `defs <name> --at <path>:<line>[:<col>]`.
    fn def_at(&self, world: &World, out: &mut impl Write) -> io::Result<()> {
        let at = self.at.expect("defs runs here with --at");
        let bad = || usage_err("--at needs <path>:<line>[:<col>]");
        let mut parts = at.rsplitn(3, ':');
        let (a, b, c) = (parts.next(), parts.next(), parts.next());
        let number = |s: Option<&str>| s.and_then(|s| s.parse::<u32>().ok());
        // `path:line:col` if the last two parts are numbers, else `path:line`.
        let (path, line, col) = match (c, number(b), number(a)) {
            (Some(path), Some(line), Some(col)) => (path.to_string(), line, Some(col)),
            (c, _, Some(line)) => {
                let path = c.into_iter().chain(b).collect::<Vec<_>>().join(":");
                (path, line, None)
            }
            _ => return Err(bad()),
        };
        let files = world.files();
        let file = files
            .binary_search_by(|f| f.path.as_str().cmp(&path))
            .map_err(|_| {
                let msg = format!("no .rs file `{path}` at {}", self.rev);
                io::Error::new(io::ErrorKind::NotFound, msg)
            })?;
        let name = self.arg.strip_prefix("r#").unwrap_or(self.arg);
        let col = col.map(|c| c.saturating_sub(1));
        let hits = edges::at(world, file as u32, line, col, Some(name));
        if self.json {
            let hits: Vec<String> = hits
                .iter()
                .map(|o| {
                    format!(
                        "{{{},\"kind\":\"{}\",{}}}",
                        at_json(world, &occ_at(o)),
                        o.kind.as_str(),
                        outcome_json(world, o.outcome)
                    )
                })
                .collect();
            return writeln!(
                out,
                "{{\"version\":{JSON_VERSION},\"command\":\"defs\",\"rev\":{},\"name\":{},\"at\":{},\"exact\":true,\"hits\":[{}]{}",
                js(self.rev),
                js(self.arg),
                js(at),
                hits.join(","),
                self.tail()
            );
        }
        writeln!(out, "# exact: what `{name}` names at {path}:{line}")?;
        for o in &hits {
            writeln!(
                out,
                "{}  {}",
                at_text(world, &occ_at(o)),
                outcome_text(world, o.outcome)
            )?;
        }
        Ok(())
    }

    /// One line per occurrence, tab-separated: place, kind, name, outcome, target place,
    /// target path or reason.
    fn edges(&self, world: &World, out: &mut impl Write) -> io::Result<()> {
        let mut result = Ok(());
        edges::occurrences(world, edges::all_files(world), None, |o| {
            if result.is_err() {
                return;
            }
            let name = world.facts(o.file).name(o.seg.name);
            let (outcome, place, detail) = match o.outcome {
                Outcome::Resolved(id) | Outcome::Dispatch(id) => {
                    let d = world.def(id);
                    // A module in a file of its own is defined by that file.
                    let place = match world.module_file(id) {
                        Some(file) => format!("{}:1:1", world.files()[file as usize].path),
                        None => format!(
                            "{}:{}:{}",
                            world.files()[id.file as usize].path,
                            d.line,
                            d.col + 1
                        ),
                    };
                    let outcome = match o.outcome {
                        Outcome::Dispatch(_) => "dispatch",
                        _ => "resolved",
                    };
                    (outcome, place, def_path(world, id))
                }
                Outcome::Root(k) => {
                    let name = world.laid.loaded.layout.crates[k as usize].name.clone();
                    ("root", String::new(), name)
                }
                Outcome::External => ("external", String::new(), String::new()),
                Outcome::Unknown(r) => ("unknown", String::new(), r.as_str().to_string()),
            };
            result = writeln!(
                out,
                "{}\t{}\t{name}\t{outcome}\t{place}\t{detail}",
                at_text(world, &occ_at(&o)),
                o.kind.as_str()
            );
        });
        result
    }
}

fn occ_at(o: &Occurrence) -> At {
    At {
        file: o.file,
        line: o.seg.line,
        col: o.seg.col,
        owner: o.owner,
    }
}

/// `path:line:col`, with a 1-based column.
fn at_text(world: &World, at: &At) -> String {
    let path = &world.files()[at.file as usize].path;
    format!("{path}:{}:{}", at.line, at.col + 1)
}

fn at_json(world: &World, at: &At) -> String {
    format!(
        "\"path\":{},\"line\":{},\"col\":{}",
        js(&world.files()[at.file as usize].path),
        at.line,
        at.col + 1
    )
}

/// The path of the definition around a place.
fn owner_path(world: &World, at: &At) -> Option<String> {
    (at.owner != u32::MAX).then(|| {
        world.path_of(DefId {
            file: at.file,
            def: at.owner,
        })
    })
}

/// `krate::module::Type::name`, with ` (impl Trait)` for an item of a trait impl.
fn def_path(world: &World, id: DefId) -> String {
    match world.impl_trait(id) {
        Some(t) => format!("{} (impl {t})", world.path_of(id)),
        None => world.path_of(id),
    }
}

/// `krate::module::name  (kind, path:line)`.
fn def_text(world: &World, id: DefId) -> String {
    let d = world.def(id);
    format!(
        "{}  ({}, {}:{})",
        def_path(world, id),
        d.kind.as_str(),
        world.files()[id.file as usize].path,
        d.line
    )
}

/// The members of a definition, without braces.
fn def_json(world: &World, id: DefId) -> String {
    let d = world.def(id);
    format!(
        "\"item\":{},\"trait\":{},\"kind\":\"{}\",\"path\":{},\"line\":{},\"col\":{}",
        js(&world.path_of(id)),
        world.impl_trait(id).map_or("null".into(), js),
        d.kind.as_str(),
        js(&world.files()[id.file as usize].path),
        d.line,
        d.col + 1
    )
}

fn outcome_text(world: &World, outcome: Outcome) -> String {
    match outcome {
        Outcome::Resolved(id) => format!("-> {}", def_text(world, id)),
        Outcome::Dispatch(id) => {
            let impls = world.dispatch(id).len();
            format!("-> {}  [dispatch: {impls} impls]", def_text(world, id))
        }
        Outcome::Root(k) => format!(
            "-> crate {}",
            world.laid.loaded.layout.crates[k as usize].name
        ),
        Outcome::External => "external".to_string(),
        Outcome::Unknown(r) => format!("unknown: {}", r.as_str()),
    }
}

/// The `outcome` member of a site and what goes with it, without braces.
fn outcome_json(world: &World, outcome: Outcome) -> String {
    match outcome {
        Outcome::Resolved(id) => {
            format!(
                "\"outcome\":\"resolved\",\"target\":{{{}}}",
                def_json(world, id)
            )
        }
        Outcome::Dispatch(id) => {
            let impls: Vec<String> = world
                .dispatch(id)
                .into_iter()
                .map(|i| format!("{{{}}}", def_json(world, i)))
                .collect();
            format!(
                "\"outcome\":\"dispatch\",\"target\":{{{}}},\"impls\":[{}]",
                def_json(world, id),
                impls.join(",")
            )
        }
        Outcome::Root(k) => format!(
            "\"outcome\":\"crate\",\"crate\":{}",
            js(&world.laid.loaded.layout.crates[k as usize].name)
        ),
        Outcome::External => "\"outcome\":\"external\"".to_string(),
        Outcome::Unknown(r) => {
            format!("\"outcome\":\"unknown\",\"reason\":{}", js(r.as_str()))
        }
    }
}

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

/// `+`, `-`, `~`, `>` (moved in) or `<` (moved out), from [`Key::what`].
fn swarm_op(what: u8) -> &'static str {
    match (
        what & swarm::ADDED != 0,
        what & swarm::REMOVED != 0,
        what & swarm::MOVED != 0,
    ) {
        (true, _, true) => ">",
        (_, true, true) => "<",
        (true, _, _) => "+",
        (_, true, _) => "-",
        _ => "~",
    }
}

/// The parts of a changed item that differ, from [`Key::what`].
fn swarm_parts(what: u8) -> Vec<&'static str> {
    [
        (swarm::SIGNATURE, "signature"),
        (swarm::BODY, "body"),
        (swarm::ATTRS, "attrs"),
    ]
    .into_iter()
    .filter_map(|(bit, s)| (what & bit != 0).then_some(s))
    .collect()
}

/// Kind and name: `fn a::f`, `impl Foo`, `use a::B`, `toplevel name!`.
fn swarm_label(k: &Key) -> String {
    match k.kind {
        "impl" => k.name.clone(),
        kind => format!("{kind} {}", k.name),
    }
}

fn class_str(c: Class) -> &'static str {
    match c {
        Class::SameItem => "same_item",
        Class::SameContainer => "same_container",
        Class::Semantic => "semantic",
    }
}

fn class_list(bits: u8) -> Vec<&'static str> {
    [Class::SameItem, Class::SameContainer, Class::Semantic]
        .into_iter()
        .filter(|&c| bits & (1 << c as u8) != 0)
        .map(class_str)
        .collect()
}

fn write_swarm_text(out: &mut impl Write, r: &Report) -> io::Result<()> {
    let d = &r.joined.diffed;
    let colliding: std::collections::BTreeSet<u16> = r
        .joined
        .collisions
        .iter()
        .flat_map(|c| [c.a, c.b])
        .collect();
    writeln!(
        out,
        "# {} branches, {} with collisions",
        d.branches.len(),
        colliding.len()
    )?;
    let mut items = vec![0usize; d.branches.len()];
    for t in &d.rows {
        items[usize::from(t.branch)] += 1;
    }
    for (i, b) in d.branches.iter().enumerate() {
        writeln!(
            out,
            "b{i}  {}  base {}  {} items  {}",
            &b.head[..10.min(b.head.len())],
            &b.merge_base[..10.min(b.merge_base.len())],
            items[i],
            b.name
        )?;
    }
    writeln!(out, "items changed by two or more branches:")?;
    for run in d.rows.chunk_by(|x, y| x.item == y.item) {
        if run.iter().all(|t| t.branch == run[0].branch) {
            continue;
        }
        let mut cells = vec![".".to_string(); d.branches.len()];
        for t in run {
            let k = &d.keys[t.key as usize];
            let parts: String = swarm_parts(k.what).iter().map(|p| &p[..1]).collect();
            cells[usize::from(t.branch)] = format!("{}{parts}", swarm_op(k.what));
        }
        let k = &d.keys[run[0].key as usize];
        let cells: Vec<String> = cells.iter().map(|c| format!("{c:<4}")).collect();
        writeln!(
            out,
            "  {} {}  [{}]  {}:{}",
            cells.join(""),
            swarm_label(k),
            k.short_id(),
            k.path,
            k.line
        )?;
    }
    writeln!(out, "collisions:")?;
    for c in &r.joined.collisions {
        let (ka, kb) = (&d.keys[c.key_a as usize], &d.keys[c.key_b as usize]);
        match c.class {
            Class::SameItem => writeln!(
                out,
                "  same item       b{} b{}  {}  {}:{}",
                c.a,
                c.b,
                swarm_label(ka),
                ka.path,
                ka.line
            )?,
            Class::SameContainer => writeln!(
                out,
                "  same {}  b{} b{}  {}: {}, {}",
                match ka.scope {
                    Scope::File => "file     ",
                    Scope::Item => "container",
                    Scope::Use => "use group",
                },
                c.a,
                c.b,
                match ka.within.as_str() {
                    "" => ka.path.clone(),
                    within => format!("{} {within}", ka.path),
                },
                swarm_label(ka),
                swarm_label(kb)
            )?,
            Class::Semantic => writeln!(
                out,
                "  signature use   b{} b{}  b{} changes {}; b{} names it in {}  {}:{}  (heuristic)",
                c.a,
                c.b,
                c.a,
                swarm_label(ka),
                c.b,
                swarm_label(kb),
                kb.path,
                kb.line
            )?,
        }
    }
    let order: Vec<String> = r.order.iter().map(|b| format!("b{b}")).collect();
    writeln!(out, "merge order: {}", order.join(" "))?;
    for rb in &r.rebases {
        writeln!(
            out,
            "rebase b{} onto b{}  [{}]",
            rb.branch,
            rb.onto,
            class_list(rb.classes).join(", ")
        )?;
    }
    Ok(())
}

fn write_swarm_json(
    out: &mut impl Write,
    base: &str,
    refs: &[String],
    r: &Report,
    stats: &Stats,
) -> io::Result<()> {
    let d = &r.joined.diffed;
    let branches: Vec<String> = d
        .branches
        .iter()
        .enumerate()
        .map(|(i, b)| {
            format!(
                "{{\"branch\":{i},\"name\":{},\"head\":\"{}\",\"merge_base\":\"{}\",\"items\":{}}}",
                js(&b.name),
                b.head,
                b.merge_base,
                d.rows.iter().filter(|t| usize::from(t.branch) == i).count()
            )
        })
        .collect();
    let items: Vec<String> = d
        .rows
        .chunk_by(|x, y| x.item == y.item)
        .map(|run| {
            let k = &d.keys[run[0].key as usize];
            let cells: Vec<String> = run
                .iter()
                .map(|t| {
                    let c = &d.keys[t.key as usize];
                    format!(
                        "{{\"branch\":{},\"op\":\"{}\",\"changed\":{},\"path\":{},\"line\":{},\"digest\":\"{}\"}}",
                        t.branch,
                        swarm_op(c.what),
                        js_list(swarm_parts(c.what)),
                        js(&c.path),
                        c.line,
                        hex(&c.digest)
                    )
                })
                .collect();
            format!(
                "{{\"id\":\"{}\",\"long_id\":{},\"kind\":\"{}\",\"name\":{},\"container\":{},\"scope\":\"{}\",\"branches\":[{}]}}",
                k.short_id(),
                js(&k.id),
                k.kind,
                js(&k.name),
                js(&k.container),
                match k.scope {
                    Scope::File => "file",
                    Scope::Item => "item",
                    Scope::Use => "use",
                },
                cells.join(",")
            )
        })
        .collect();
    let collisions: Vec<String> = r
        .joined
        .collisions
        .iter()
        .map(|c| {
            let (ka, kb) = (&d.keys[c.key_a as usize], &d.keys[c.key_b as usize]);
            format!(
                "{{\"class\":\"{}\",\"heuristic\":{},\"a\":{},\"b\":{},\"item_a\":\"{}\",\"item_b\":\"{}\",\"path_a\":{},\"line_a\":{},\"path_b\":{},\"line_b\":{}}}",
                class_str(c.class),
                c.class == Class::Semantic,
                c.a,
                c.b,
                ka.short_id(),
                kb.short_id(),
                js(&ka.path),
                ka.line,
                js(&kb.path),
                kb.line
            )
        })
        .collect();
    let rebases: Vec<String> = r
        .rebases
        .iter()
        .map(|rb| {
            format!(
                "{{\"branch\":{},\"onto\":{},\"classes\":{}}}",
                rb.branch,
                rb.onto,
                js_list(class_list(rb.classes))
            )
        })
        .collect();
    let order: Vec<String> = r.order.iter().map(u16::to_string).collect();
    let mut st = stats_json(stats, None);
    st.pop();
    st.push_str(&format!(
        ",\"nodes_read\":{},\"outlines_read\":{},\"blobs_read\":{},\"rows\":{},\"mentions\":{}}}",
        d.nodes_read,
        d.outlines_read,
        d.blobs_read,
        d.rows.len(),
        d.mentions.len()
    ));
    writeln!(
        out,
        "{{\"version\":{JSON_VERSION},\"command\":\"swarm\",\"base\":{},\"refs\":{},\"branches\":[{}],\"items\":[{}],\"collisions\":[{}],\"merge_order\":[{}],\"rebases\":[{}],\"stats\":{st}}}",
        js(base),
        js_list(refs),
        branches.join(","),
        items.join(","),
        collisions.join(","),
        order.join(","),
        rebases.join(",")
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
