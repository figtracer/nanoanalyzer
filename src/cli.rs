//! The commands: their arguments, how one runs against a session, and their output. The command
//! line and the MCP server (see [`crate::mcp`]) both build a [`Request`] and run it through
//! [`Session::respond`], so a tool and its command give the same answer.

use std::{
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use crate::{
    api, budget, context, coverage,
    edges::{self, At, Occurrence, Refs},
    history,
    impact::{self, Level, Selection, Side, What},
    json::js,
    macros::Macros,
    outline::{Item, Kind, UseEdge},
    query::{self, Change, FileStatus, ItemDiff},
    resolve::{DefId, Outcome, World},
    source::{GitSource, ObjectId, name_text},
    store::{Store, StoreIo},
    swarm::{self, Class, Key, Report, Scope},
    symtree::{FactStats, Index, Reads, Stats, hex},
    worker::Worker,
};

const USAGE: &str =
    "usage: nanoanalyzer [-C <repo>] [--stats] [--macros] [--format text|json] [--budget N]
                    <command> [args]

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
  impact <from>..<to> | <from>        the items that can reach a changed item, each with its
                                      first step there, certain or possible
  tests <from>..<to> | <from> [--coverage <rev>]
                                      the tests that can reach a changed item, with a nextest
                                      filter and cargo commands; whole packages for what the
                                      items do not show; --coverage drops the tests whose
                                      coverage at <rev> rules out every change they reach
  api <from>..<to> | <from> <to>      the public API changes of each library crate, each
                                      major, minor or unknown by a named rule, and the
                                      version bump they need against the manifest's
  context <rev> <target> [--part <part>]
                                      what an edit of an item needs: first its signature,
                                      its direct callers and callees and its tests, in
                                      --budget tokens (default 800); --part gives one part
                                      in full: source, callers, callees, tests, history or
                                      all (default budget 4000, all 8000)
  history <rev> <target>              the commits that changed an item, newest first: its
                                      signature, body or attributes, a rename, a move, its
                                      addition; a target as for context, but no range
  coverage import <rev> <report>... [--test <name>]
                                      store lcov or llvm-cov JSON line coverage of the
                                      files at <rev>, by blob; as one test's with --test
  coverage import <rev> --suite <list>
                                      store the coverage of each test of a suite: <list>
                                      has `<binary id>$<test>\t<report>` lines
  coverage <rev> <path>               the coverage of each item of a file: lines run of
                                      those instrumented, and the tests that ran it
  mcp                                 serve the commands as MCP tools over stdio

An <item> is a name or the end of a path: `run`, `Type::new`, `krate::module::run`.
A context <target> is an item, <path>:<line>, or <from>..<to> for the items a range changed.
impact and tests take `<from> <to>` too; with `<from>` alone they compare it with the working
tree, and `<a>...<b>` starts at the merge base.
--format json prints one JSON object for index, defs, refs, callers, callees, item-diff,
swarm, impact, tests, api, context, history and coverage.
--budget N cuts text output to N tokens (4 bytes each) at a line, and says what it cut.
--macros expands the calls of the repository's macro_rules! where their macro is certain, so
that what they write resolves; a cold run takes longer and the store grows.
The store is $NANOANALYZER_STORE, else ~/.nanoanalyzer/store.";

/// Stack of the thread that runs a command. Deriving and querying recurse once per directory
/// level, up to `symtree::MAX_TREE_DEPTH` (2048) levels, and a query that derives a damaged
/// node again, from a store that an older build wrote without the limit, can stack two such
/// walks. 2048 levels fit in a 2 MB stack in a release build and in 8 MB in a test build, so
/// this holds the two walks 8 and 2 times over.
pub const COMMAND_STACK: usize = 32 << 20;

/// An argument as text. Bytes that are not UTF-8 become `\xNN`, as in tree entry names.
fn text(arg: &OsString) -> String {
    arg.clone()
        .into_string()
        .unwrap_or_else(|arg| name_text(arg.as_encoded_bytes()))
}

/// One command with its arguments. Revisions stay as given, for git.
#[derive(Clone, Debug)]
pub enum Command {
    Index {
        rev: OsString,
    },
    Outline {
        rev: OsString,
        path: String,
    },
    Symbols {
        rev: OsString,
        query: String,
        limit: usize,
    },
    Defs {
        rev: OsString,
        name: String,
        from: Option<String>,
    },
    DefAt {
        rev: OsString,
        name: String,
        at: String,
    },
    Refs {
        rev: OsString,
        ident: String,
    },
    Resolved {
        rev: OsString,
        item: String,
    },
    Callers {
        rev: OsString,
        item: String,
    },
    Callees {
        rev: OsString,
        item: String,
    },
    Edges {
        rev: OsString,
    },
    ItemDiff {
        from: OsString,
        to: OsString,
    },
    Swarm {
        base: String,
        refs: Vec<String>,
        patterns: Vec<String>,
    },
    Impact {
        range: Vec<String>,
    },
    Tests {
        range: Vec<String>,
        /// Narrow the selection by the per-test coverage imported at this revision.
        coverage: Option<String>,
    },
    Api {
        range: Vec<String>,
    },
    Context {
        rev: OsString,
        target: String,
        part: context::Part,
    },
    History {
        rev: OsString,
        target: String,
    },
    CoverageImport {
        rev: OsString,
        reports: Vec<String>,
        test: Option<String>,
    },
    /// `coverage import <rev> --suite <list>`: per-test coverage of a whole suite.
    CoverageSuite {
        rev: OsString,
        list: String,
    },
    Coverage {
        rev: OsString,
        path: String,
    },
}

impl Command {
    /// The name on the command line.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Index { .. } => "index",
            Command::Outline { .. } => "outline",
            Command::Symbols { .. } => "symbols",
            Command::Defs { .. } | Command::DefAt { .. } => "defs",
            Command::Refs { .. } | Command::Resolved { .. } => "refs",
            Command::Callers { .. } => "callers",
            Command::Callees { .. } => "callees",
            Command::Edges { .. } => "edges",
            Command::ItemDiff { .. } => "item-diff",
            Command::Swarm { .. } => "swarm",
            Command::Impact { .. } => "impact",
            Command::Tests { .. } => "tests",
            Command::Api { .. } => "api",
            Command::Context { .. } => "context",
            Command::History { .. } => "history",
            Command::CoverageImport { .. }
            | Command::CoverageSuite { .. }
            | Command::Coverage { .. } => "coverage",
        }
    }

    /// Whether `--format json` is supported.
    fn has_json(&self) -> bool {
        !matches!(
            self,
            Command::Outline { .. } | Command::Symbols { .. } | Command::Edges { .. }
        )
    }
}

/// A command and how to print its answer.
#[derive(Clone, Debug)]
pub struct Request {
    pub command: Command,
    pub json: bool,
    pub stats: bool,
    /// Whether the worlds that the command builds expand macro calls (`--macros`).
    pub macros: Macros,
    /// For `context`, the tokens to pack; for the others, where to cut the text output.
    pub budget: Option<usize>,
}

impl Request {
    /// Rejects what the command does not support.
    pub fn check(self) -> io::Result<Request> {
        if self.json && !self.command.has_json() {
            let msg = format!("--format json is not supported for {}", self.command.name());
            return Err(usage_err(&msg));
        }
        if self.json && self.budget.is_some() && !matches!(self.command, Command::Context { .. }) {
            return Err(usage_err(
                "--budget cuts text output: use it without --format json",
            ));
        }
        Ok(self)
    }
}

/// What the command line asks for.
pub enum Parsed {
    Help,
    /// Wrong arguments: print the usage and exit with status 2.
    Usage,
    Mcp {
        repo: PathBuf,
    },
    Run {
        repo: PathBuf,
        request: Request,
    },
}

/// Parses the command line, without the program name.
pub fn parse(mut args: Vec<OsString>) -> io::Result<Parsed> {
    let mut repo = PathBuf::from(".");
    let mut stats = false;
    let mut macros = Macros::Off;
    let mut json = false;
    let mut budget = None;
    let mut limit = 100usize;
    let mut from_file = None;
    let mut at = None;
    let mut resolved = false;
    let mut ref_patterns = Vec::new();
    let mut test = None;
    let mut suite = None;
    let mut coverage = None;
    let mut part = None;
    // Each positional argument as text, and as given, for revisions.
    let mut rest = Vec::new();
    let mut raw = Vec::new();
    while !args.is_empty() {
        let a = args.remove(0);
        let mut value = || (!args.is_empty()).then(|| text(&args.remove(0)));
        match text(&a).as_str() {
            "-C" => {
                if args.is_empty() {
                    return Err(usage_err("-C needs a path"));
                }
                repo = PathBuf::from(args.remove(0))
            }
            "--stats" => stats = true,
            "--macros" => macros = Macros::On,
            "--format" => {
                json = match value().as_deref() {
                    Some("json") => true,
                    Some("text") => false,
                    _ => return Err(usage_err("--format needs `text` or `json`")),
                }
            }
            "--budget" => {
                budget = Some(
                    value()
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(|| usage_err("--budget needs a number"))?,
                )
            }
            "--limit" => {
                limit = value()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| usage_err("--limit needs a number"))?
            }
            "--from" => from_file = Some(value().ok_or_else(|| usage_err("--from needs a path"))?),
            "--at" => {
                at = Some(value().ok_or_else(|| usage_err("--at needs <path>:<line>[:<col>]"))?)
            }
            "--resolved" => resolved = true,
            "--test" => test = Some(value().ok_or_else(|| usage_err("--test needs a name"))?),
            "--suite" => suite = Some(value().ok_or_else(|| usage_err("--suite needs a list"))?),
            "--coverage" => {
                coverage = Some(value().ok_or_else(|| usage_err("--coverage needs a revision"))?)
            }
            "--part" => {
                let p = value().ok_or_else(|| usage_err("--part needs a part"))?;
                part = Some(context::Part::parse(&p).ok_or_else(|| {
                    usage_err(&format!(
                        "--part is one of: brief, {}",
                        context::Part::NAMES
                    ))
                })?)
            }
            "--refs" => {
                ref_patterns.push(value().ok_or_else(|| usage_err("--refs needs a pattern"))?)
            }
            "-h" | "--help" => return Ok(Parsed::Help),
            arg => {
                rest.push(arg.to_string());
                raw.push(a);
            }
        }
    }
    let Some((cmd, args)) = rest.split_first() else {
        return Ok(Parsed::Usage);
    };
    let args: Vec<String> = args.to_vec();
    let rev = || raw[1].clone();
    let n = args.len();
    let command = match (cmd.as_str(), n) {
        ("mcp", 0) if !stats && !json && budget.is_none() && macros == Macros::Off => {
            return Ok(Parsed::Mcp { repo });
        }
        ("index", 1) => Command::Index { rev: rev() },
        ("edges", 1) => Command::Edges { rev: rev() },
        ("outline", 2) => Command::Outline {
            rev: rev(),
            path: args[1].clone(),
        },
        ("symbols", 2) => Command::Symbols {
            rev: rev(),
            query: args[1].clone(),
            limit,
        },
        ("defs", 2) => match at.take() {
            Some(at) => Command::DefAt {
                rev: rev(),
                name: args[1].clone(),
                at,
            },
            None => Command::Defs {
                rev: rev(),
                name: args[1].clone(),
                from: from_file.take(),
            },
        },
        ("refs", 2) if resolved => Command::Resolved {
            rev: rev(),
            item: args[1].clone(),
        },
        ("refs", 2) => Command::Refs {
            rev: rev(),
            ident: args[1].clone(),
        },
        ("callers", 2) => Command::Callers {
            rev: rev(),
            item: args[1].clone(),
        },
        ("callees", 2) => Command::Callees {
            rev: rev(),
            item: args[1].clone(),
        },
        ("context", 1) => match context::Target::parse(&args[0]) {
            context::Target::Range(_, to) => Command::Context {
                rev: to.into(),
                target: args[0].clone(),
                part: part.take().unwrap_or(context::Part::Brief),
            },
            _ => return Ok(Parsed::Usage),
        },
        ("context", 2) => Command::Context {
            rev: rev(),
            target: args[1].clone(),
            part: part.take().unwrap_or(context::Part::Brief),
        },
        ("coverage", 2) if args[0] == "import" && test.is_none() && suite.is_some() => {
            Command::CoverageSuite {
                rev: raw[2].clone(),
                list: suite.take().expect("matched"),
            }
        }
        ("coverage", 3..) if args[0] == "import" => Command::CoverageImport {
            rev: raw[2].clone(),
            reports: args[2..].to_vec(),
            test: test.take(),
        },
        ("coverage", 2) => Command::Coverage {
            rev: rev(),
            path: args[1].clone(),
        },
        ("history", 2)
            if !matches!(context::Target::parse(&args[1]), context::Target::Range(..)) =>
        {
            Command::History {
                rev: rev(),
                target: args[1].clone(),
            }
        }
        ("item-diff", 2) => Command::ItemDiff {
            from: rev(),
            to: raw[2].clone(),
        },
        ("swarm", _) if n + ref_patterns.len() >= 2 => Command::Swarm {
            base: args[0].clone(),
            refs: args[1..].to_vec(),
            patterns: std::mem::take(&mut ref_patterns),
        },
        ("impact", 1 | 2) => Command::Impact { range: args },
        ("tests", 1 | 2) => Command::Tests {
            range: args,
            coverage: coverage.take(),
        },
        ("api", 1 | 2) => Command::Api { range: args },
        _ => return Ok(Parsed::Usage),
    };
    let used = |c: &Command| match c {
        Command::Defs { .. } | Command::DefAt { .. } => resolved || at.is_some(),
        Command::Refs { .. } | Command::Resolved { .. } => at.is_some(),
        _ => resolved || at.is_some(),
    };
    if used(&command)
        || !ref_patterns.is_empty()
        || suite.is_some()
        || coverage.is_some()
        || part.is_some()
    {
        return Ok(Parsed::Usage);
    }
    Ok(Parsed::Run {
        repo,
        request: Request {
            command,
            json,
            stats,
            macros,
            budget,
        }
        .check()?,
    })
}

/// Runs the command line.
pub fn run(args: Vec<OsString>) -> io::Result<ExitCode> {
    match parse(args)? {
        Parsed::Help => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        Parsed::Usage => {
            eprintln!("{USAGE}");
            Ok(ExitCode::from(2))
        }
        Parsed::Mcp { repo } => {
            let session = Session::open(&repo, crate::mcp::CACHE_BYTES, crate::mcp::REVISIONS)?;
            crate::mcp::serve(session, io::stdin().lock(), io::stdout().lock())?;
            Ok(ExitCode::SUCCESS)
        }
        Parsed::Run { repo, request } => {
            let mut session = Session::open(&repo, 0, 1)?;
            session.respond(&request, &mut io::stdout().lock())?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// A repository open for commands, with what earlier commands loaded. The command line runs one
/// command per session; the MCP server runs every call in one.
pub struct Session {
    pub repo: PathBuf,
    pub ix: Index<GitSource>,
    pub loads: Loads,
    /// The I/O counters when the current command started.
    io_at_start: (StoreIo, (u64, u64), u64),
}

impl Session {
    /// Opens `repo`. Up to `cache_bytes` of store records and `worlds` loaded revisions stay in
    /// memory between commands.
    pub fn open(repo: &Path, cache_bytes: usize, worlds: usize) -> io::Result<Session> {
        let source = GitSource::open(repo)?;
        let mut ix = Index::new(
            source,
            Store::open(&Store::default_root()?).with_cache(cache_bytes),
        );
        ix.parse_in_child(Worker::new());
        Ok(Session {
            repo: repo.to_path_buf(),
            ix,
            loads: Loads::new(worlds),
            io_at_start: Default::default(),
        })
    }

    /// Runs `req` and writes its answer, cut to the budget if it has one. `--stats` and the
    /// counters go to stderr.
    pub fn respond(&mut self, req: &Request, out: &mut impl Write) -> io::Result<()> {
        let ix = &mut self.ix;
        ix.macros = req.macros;
        (ix.stats, ix.reads) = Default::default();
        (ix.fact_stats, ix.mark_stats, ix.api_stats) = Default::default();
        self.io_at_start = (
            ix.store.io(),
            ix.source.objects_read(),
            ix.parse_processes(),
        );
        let rename_candidates = match (req.budget, &req.command) {
            (Some(budget), cmd) if !matches!(cmd, Command::Context { .. }) => {
                let mut buf = Vec::new();
                let n = self.execute(req, &mut buf)?;
                out.write_all(&budget::cut(&buf, budget))?;
                n
            }
            _ => self.execute(req, out)?,
        };
        self.print_counters(rename_candidates);
        Ok(())
    }

    /// Runs `req`. Returns the rename candidates that an item-diff held, for the counters.
    fn execute(&mut self, req: &Request, out: &mut impl Write) -> io::Result<Option<u64>> {
        let (json, stats) = (req.json, req.stats);
        let ix = &mut self.ix;
        let tree = match &req.command {
            Command::Swarm {
                base,
                refs,
                patterns,
            } => {
                let mut refs = refs.clone();
                for p in patterns {
                    refs.extend(ix.source.refs_matching(p)?);
                }
                if refs.is_empty() {
                    return Err(usage_err("swarm: no refs match"));
                }
                let resolved = swarm::Refs {
                    base: base.clone(),
                    refs: refs.clone(),
                }
                .resolve(&mut ix.source)?;
                let mut trees = GitSource::open(&self.repo)?;
                let report = resolved
                    .diff(ix, |commit| trees.resolve_tree(commit))?
                    .join()
                    .report();
                if json {
                    write_swarm_json(out, base, &refs, &report, &ix.stats)?;
                } else {
                    write_swarm_text(out, &report)?;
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
                return Ok(None);
            }
            Command::Impact { range } | Command::Tests { range, .. } => {
                let (from, to, range) = self.range(range)?;
                let trees = (range.from.clone(), range.to.clone());
                let suite = match &req.command {
                    Command::Tests {
                        coverage: Some(rev),
                        ..
                    } => Some(coverage::SuiteView::load(self, rev)?),
                    _ => None,
                };
                // Coverage of another revision than the base: the changes since it, too.
                let stale = match &suite {
                    Some(suite) if suite.tree != range.from => {
                        let since = impact::Range {
                            from: suite.tree.clone(),
                            to: range.from.clone(),
                        };
                        let mut sel = since
                            .load_with(&mut self.ix, |ix, tree| self.loads.take_side(ix, tree))?
                            .scope()
                            .walk()
                            .select();
                        let ruling = coverage::Ruling::of(self, &mut sel, suite)?;
                        self.loads.give_back(sel);
                        Some(ruling)
                    }
                    _ => None,
                };
                let mut selection = range
                    .load_with(&mut self.ix, |ix, tree| self.loads.take_side(ix, tree))?
                    .scope()
                    .walk()
                    .select();
                let narrowed = match &suite {
                    Some(suite) => {
                        let ruling = coverage::Ruling::of(self, &mut selection, suite)?;
                        Some(coverage::Narrowed::of(suite, &ruling, stale.as_ref()))
                    }
                    None => None,
                };
                let narrowed = narrowed.as_ref();
                let ix = &self.ix;
                let to = to.as_deref().unwrap_or("(working tree)");
                match (&req.command, json) {
                    (Command::Impact { .. }, false) => {
                        write_impact_text(out, &from, to, &selection)?
                    }
                    (Command::Impact { .. }, true) => {
                        write_impact_json(out, &from, to, &selection, ix)?
                    }
                    (_, false) => write_tests_text(out, &from, to, &selection, narrowed)?,
                    (_, true) => write_tests_json(out, &from, to, &selection, narrowed, ix)?,
                }

                if stats {
                    eprintln!("{}", impact_stats(&selection, ix, false));
                }
                if let (Command::Tests { .. }, false) = (&req.command, json) {
                    let changed = coverage::of_range(self, &trees.0, &trees.1)?;
                    coverage::write_changed_text(out, &changed)?;
                }
                self.loads.give_back(selection);
                return Ok(None);
            }
            Command::Api { range } => {
                let (from, to, range) = self.range(range)?;
                let old = api::Side::load(&mut self.ix, &range.from)?;
                let new = api::Side::load(&mut self.ix, &range.to)?;
                let reports = api::compare(&old, &new);
                let to = to.as_deref().unwrap_or("(working tree)");
                match json {
                    true => write_api_json(out, &from, to, &reports, &self.ix)?,
                    false => write_api_text(out, &reports)?,
                }
                if stats {
                    let (f, a) = (self.ix.fact_stats, self.ix.api_stats);
                    eprintln!(
                        "facts: parsed {}, reused {}; api: parsed {}, reused {}",
                        f.parsed, f.reused, a.parsed, a.reused
                    );
                }
                return Ok(None);
            }
            Command::Index { rev }
            | Command::Outline { rev, .. }
            | Command::Symbols { rev, .. }
            | Command::Defs { rev, .. }
            | Command::DefAt { rev, .. }
            | Command::Refs { rev, .. }
            | Command::Resolved { rev, .. }
            | Command::Callers { rev, .. }
            | Command::Callees { rev, .. }
            | Command::Edges { rev }
            | Command::Context { rev, .. }
            | Command::History { rev, .. }
            | Command::CoverageImport { rev, .. }
            | Command::CoverageSuite { rev, .. }
            | Command::Coverage { rev, .. } => ix.source.resolve_tree(rev)?,
            Command::ItemDiff { from, .. } => ix.source.resolve_tree(from)?,
        };
        let edge = match &req.command {
            Command::Callers { rev, item } => Some(("callers", rev, item, None)),
            Command::Callees { rev, item } => Some(("callees", rev, item, None)),
            Command::Resolved { rev, item } => Some(("refs", rev, item, None)),
            Command::DefAt { rev, name, at } => Some(("defs", rev, name, Some(at.as_str()))),
            Command::Edges { rev } => Some(("edges", rev, &String::new(), None)),
            _ => None,
        };
        // The edge queries read facts, which need no symbol tree.
        if let Some((cmd, rev, arg, at)) = edge {
            let world = self.loads.world(&mut self.ix, &tree)?;
            let query = EdgeQuery {
                cmd,
                rev: &text(rev),
                arg,
                at,
                json,
                facts: self.ix.fact_stats,
            };
            query.run(world, out)?;
            if stats {
                let f = self.ix.fact_stats;
                eprintln!("facts: parsed {}, reused {}", f.parsed, f.reused);
            }
            return Ok(None);
        }
        if let Command::CoverageSuite { rev, list } = &req.command {
            let listed = std::fs::read_to_string(list)
                .map_err(|e| io::Error::new(e.kind(), format!("{list}: {e}")))?;
            let mut tests = Vec::new();
            for line in listed.lines().filter(|l| !l.trim().is_empty()) {
                let Some((name, report)) = line.split_once('\t') else {
                    return Err(usage_err("--suite lines are `<test>\\t<report>`"));
                };
                tests.push((name.to_string(), report.to_string()));
            }
            let done = coverage::import_suite(self, &tree, &tests)?;
            match json {
                true => writeln!(
                    out,
                    "{{\"version\":{JSON_VERSION},\"command\":\"coverage import\",\"rev\":{},\"tests\":{},\"report_bytes\":{},\"files\":{},\"blobs\":{},\"rows\":{},\"record_bytes\":{},\"unmapped\":{},\"mismatched\":{}}}",
                    js(&text(rev)),
                    done.tests,
                    done.report_bytes,
                    done.files,
                    done.blobs,
                    done.rows,
                    done.record_bytes,
                    done.unmapped.len(),
                    js_list(&done.mismatched)
                )?,
                false => {
                    writeln!(
                        out,
                        "imported {} tests at {}: {} blobs, {} test rows, {} bytes stored from {} bytes of reports",
                        done.tests,
                        text(rev),
                        done.blobs,
                        done.rows,
                        done.record_bytes,
                        done.report_bytes
                    )?;
                    for m in &done.mismatched {
                        writeln!(out, "  report lines past the end of the file: {m}")?;
                    }
                }
            }
            return Ok(None);
        }
        if let Command::CoverageImport { rev, reports, test } = &req.command {
            let mut texts = Vec::new();
            for r in reports {
                let t = std::fs::read_to_string(r)
                    .map_err(|e| io::Error::new(e.kind(), format!("{r}: {e}")))?;
                texts.push(t);
            }
            let done = coverage::import(self, &tree, &texts, test.as_deref())?;
            let mut blobs: Vec<&str> = done.files.iter().map(|f| f.2.as_str()).collect();
            blobs.sort_unstable();
            blobs.dedup();
            let unmapped: Vec<String> = done.unmapped.iter().map(|u| js(u)).collect();
            match json {
                true => writeln!(
                    out,
                    "{{\"version\":{JSON_VERSION},\"command\":\"coverage import\",\"rev\":{},\"files\":{},\"blobs\":{},\"unmapped\":[{}]}}",
                    js(&text(rev)),
                    done.files.len(),
                    blobs.len(),
                    unmapped.join(",")
                )?,
                false => {
                    let what = test
                        .as_ref()
                        .map_or(String::new(), |t| format!(" as test {t}"));
                    writeln!(
                        out,
                        "imported {} files ({} blobs) at {}{what}",
                        done.files.len(),
                        blobs.len(),
                        text(rev)
                    )?;
                    for u in &done.unmapped {
                        writeln!(out, "  not in the tree: {u}")?;
                    }
                }
            }
            return Ok(None);
        }
        if let Command::Coverage { rev, path } = &req.command {
            let found = coverage::of_file(self, &tree, path)?;
            match json {
                true => {
                    let (blob_text, suite) = match &found {
                        Some((blob, _)) => (
                            Some(self.ix.blob(blob)?),
                            coverage::suite_tests(self, &tree, blob, path)?,
                        ),
                        None => (None, None),
                    };
                    coverage::write_report_json(
                        out,
                        &text(rev),
                        path,
                        &found,
                        blob_text.as_deref(),
                        suite.as_deref(),
                    )?
                }
                false => coverage::write_report_text(out, &text(rev), path, &found)?,
            }
            return Ok(None);
        }
        if let Command::History { rev, target } = &req.command {
            let rev = text(rev);
            let commit = self.ix.source.resolve_commit(&rev)?;
            let found = context::Target::parse(target).find(self, &tree, &rev)?;
            let mut items = Vec::new();
            for (path, it) in found.items() {
                let h = history::walk(
                    self,
                    &commit,
                    &path,
                    &it,
                    history::LIMIT,
                    history::MAX_FILE_COMMITS,
                )?;
                items.push((path, it, h));
            }
            match json {
                true => history::write_json(out, &rev, target, &items)?,
                false => history::write_text(out, &rev, &items)?,
            }
            return Ok(None);
        }
        if let Command::Context { rev, target, part } = &req.command {
            let budget = req.budget.unwrap_or(part.budget());
            let packed = context::Target::parse(target)
                .find(self, &tree, &text(rev))?
                .gather(self)?
                .view(*part, budget);
            match json {
                true => packed.write_json(out, target)?,
                false => packed.write_text(out, target)?,
            }
            if stats {
                let f = self.ix.fact_stats;
                eprintln!("facts: parsed {}, reused {}", f.parsed, f.reused);
            }
            return Ok(None);
        }
        let ix = &mut self.ix;
        // `item-diff` reads the git trees of its two revisions and parses only the files that
        // differ, so it derives no symbol tree.
        let root = match &req.command {
            Command::ItemDiff { .. } => None,
            _ => Some(ix.derive(&tree)?),
        };
        let mut rename_candidates = None;
        match &req.command {
            Command::Index { rev } if json => writeln!(
                out,
                "{{\"version\":{JSON_VERSION},\"command\":\"index\",\"rev\":{},\"root\":\"{}\",\"stats\":{}}}",
                js(&text(rev)),
                hex(&root.expect("index derives")),
                stats_json(&ix.stats, None)
            )?,
            Command::Index { .. } => writeln!(out, "{}", hex(&root.expect("index derives")))?,
            Command::Outline { rev, path } => {
                let blob = ix.find_file(&tree, path)?.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("no .rs file `{path}` at {}", text(rev)),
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
            Command::Symbols { query, limit, .. } => {
                let hits = query::symbols(ix, &tree, query)?;
                for h in hits.iter().take(*limit) {
                    writeln!(out, "{}:{}  {}", h.path, h.item.line, describe(&h.item))?;
                }
                if hits.len() > *limit {
                    writeln!(out, "# {} more; use --limit", hits.len() - limit)?;
                }
            }
            Command::Defs { rev, name, from } => {
                if let Some(f) = from
                    && ix.find_file(&tree, f)?.is_none()
                {
                    eprintln!(
                        "nanoanalyzer: warning: no .rs file `{f}` at {}; ranking without --from",
                        text(rev)
                    );
                }
                let hits = query::defs(ix, &tree, name, from.as_deref())?;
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
                        js(&text(rev)),
                        js(name),
                        from.as_deref().map_or("null".into(), js),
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
            Command::Refs { rev, ident } => {
                let hits = query::refs(ix, &tree, ident)?;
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
                        js(&text(rev)),
                        js(ident),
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
            Command::ItemDiff { from, to } => {
                let to_tree = ix.source.resolve_tree(to)?;
                let diff = query::item_diff(ix, &tree, &to_tree)?;
                if json {
                    write_item_diff_json(out, &text(from), &text(to), &diff, &ix.stats)?;
                } else {
                    write_item_diff_text(out, &diff)?;
                }
                if stats {
                    eprintln!(
                        "diff: nodes read {}, outlines read {}",
                        diff.nodes_read, diff.outlines_read
                    );
                }
                rename_candidates = Some(diff.rename_candidates);
            }
            _ => unreachable!("the other commands returned above"),
        }
        let item_diff = matches!(req.command, Command::ItemDiff { .. });
        let index = matches!(req.command, Command::Index { .. });
        if stats && !item_diff && !index {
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
        Ok(rename_candidates)
    }

    /// The two revisions of `impact` and `tests`: `a..b`, `a...b` (from the merge base),
    /// `a b`, or `a` against the working tree. Returns them as given and their trees.
    fn range(&mut self, args: &[String]) -> io::Result<(String, Option<String>, impact::Range)> {
        let source = &mut self.ix.source;
        let (from, to) = match args {
            [range] => match range.split_once("...") {
                Some((a, b)) => {
                    let (a, b) = (source.resolve_commit(a)?, source.resolve_commit(b)?);
                    let base = source.merge_base(&a, &b)?.ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "no common history")
                    })?;
                    (base, Some(b))
                }
                None => match range.split_once("..") {
                    Some((a, b)) => (a.to_string(), Some(b.to_string())),
                    None => (range.to_string(), None),
                },
            },
            [from, to] => (from.to_string(), Some(to.to_string())),
            _ => {
                return Err(usage_err(
                    "impact and tests take one range or two revisions",
                ));
            }
        };
        let range = impact::Range {
            from: source.resolve_tree(&from)?,
            to: match &to {
                Some(to) => source.resolve_tree(to)?,
                None => source.worktree_tree()?,
            },
        };
        Ok((from, to, range))
    }

    /// Prints the I/O counters of the current command to stderr if [`COUNTERS_ENV`] is set.
    fn print_counters(&self, rename_candidates: Option<u64>) {
        if !std::env::var_os(COUNTERS_ENV).is_some_and(|v| !v.is_empty()) {
            return;
        }
        let ix = &self.ix;
        let (io0, (objects0, object_bytes0), processes0) = self.io_at_start;
        let io = ix.store.io();
        let (objects, object_bytes) = ix.source.objects_read();
        eprintln!(
            "counters: store reads {} ({} bytes), misses {}, writes {} ({} bytes); \
             git objects read {} ({} bytes); parse processes {}",
            io.reads - io0.reads,
            io.read_bytes - io0.read_bytes,
            io.misses - io0.misses,
            io.writes - io0.writes,
            io.write_bytes - io0.write_bytes,
            objects - objects0,
            object_bytes - object_bytes0,
            ix.parse_processes() - processes0
        );
        if let Some(n) = rename_candidates {
            eprintln!("counters: rename candidates held {n}");
        }
        let m = ix.macro_stats;
        if m != Default::default() {
            eprintln!(
                "counters (macros): rounds {}, files expanded {}, calls expanded {}, bytes \
                 parsed {}, records read {}, written {} ({} bytes)",
                m.rounds, m.files, m.calls, m.parsed, m.read, m.written, m.written_bytes
            );
        }
        let w = ix.source.walk_stats();
        if w != Default::default() {
            // Totals of the session: the walk keeps what it read across requests.
            eprintln!(
                "counters (history walk): commits from the commit-graph {}, from objects {}; \
                 first-parent checks a changed-path filter answered {}, could not {}",
                w.graph_commits, w.object_commits, w.filter_no, w.filter_maybe
            );
        }
        if ix.store.cache_capacity() > 0 {
            let l = self.loads.counters;
            eprintln!(
                "counters: cache hits {} ({} bytes), held {} records ({} bytes), evictions {}; \
                 revisions loaded {}, reused {}; walks built the uses of {} names, expanded {} \
                 units, looked at {} uses",
                io.cache_hits - io0.cache_hits,
                io.cache_hit_bytes - io0.cache_hit_bytes,
                io.cache_records,
                io.cache_bytes,
                io.cache_evictions - io0.cache_evictions,
                l.built,
                l.reused,
                l.walk_names,
                l.walk_units,
                l.walk_uses
            );
        }
    }
}

/// A revision loaded for the resolver, alone or with the marks that `impact` walks.
enum Load {
    World(Box<World>),
    Side(Box<Side>),
}

/// How many revisions [`Loads`] built and how many it served from memory, for how many
/// names the walks built their uses, and how many units and uses they looked at, since it
/// started. A side keeps those uses for its next walk.
#[derive(Clone, Copy, Debug, Default)]
pub struct LoadCounters {
    pub built: u64,
    pub reused: u64,
    pub walk_names: u64,
    pub walk_units: u64,
    pub walk_uses: u64,
}

/// The revisions that recent commands loaded, by tree, oldest first. A load is a pure function
/// of its tree, so one in memory is as good as one built again.
pub struct Loads {
    cap: usize,
    held: Vec<(ObjectId, Macros, Load)>,
    pub counters: LoadCounters,
}

impl Loads {
    /// Holds up to `cap` revisions; at least the one in use.
    pub fn new(cap: usize) -> Loads {
        Loads {
            cap: cap.max(1),
            held: Vec::new(),
            counters: LoadCounters::default(),
        }
    }

    /// The load of `tree` built with `macros`, out of the cache.
    fn find(&mut self, tree: &str, macros: Macros) -> Option<Load> {
        let i = (self.held.iter()).position(|(t, m, _)| t == tree && *m == macros)?;
        self.counters.reused += 1;
        Some(self.held.remove(i).2)
    }

    fn hold(&mut self, tree: ObjectId, load: Load) -> &Load {
        if self.held.len() >= self.cap {
            self.held.remove(0);
        }
        let macros = match &load {
            Load::World(w) => w.macros,
            Load::Side(s) => s.world.macros,
        };
        self.held.push((tree, macros, load));
        &self.held.last().expect("pushed").2
    }

    /// The resolver's world of `tree`.
    pub fn world(&mut self, ix: &mut Index<GitSource>, tree: &str) -> io::Result<&World> {
        let load = match self.find(tree, ix.macros) {
            Some(load) => load,
            None => {
                self.counters.built += 1;
                Load::World(Box::new(World::build(ix, tree)?))
            }
        };
        Ok(match self.hold(tree.to_string(), load) {
            Load::World(w) => w,
            Load::Side(s) => &s.world,
        })
    }

    /// The side of `tree` for a walk, out of the cache until [`Loads::give_back`].
    pub fn take_side(&mut self, ix: &mut Index<GitSource>, tree: &str) -> io::Result<Side> {
        match self.find(tree, ix.macros) {
            Some(Load::Side(side)) => Ok(*side),
            Some(Load::World(world)) => Side::of_world(ix, tree, *world),
            None => {
                self.counters.built += 1;
                Side::load(ix, tree)
            }
        }
    }

    /// Holds the two sides of a finished walk again.
    pub fn give_back(&mut self, selection: Selection) {
        let cone = selection.cone;
        for c in [&cone.old.counters, &cone.new.counters] {
            self.counters.walk_names += c.names;
            self.counters.walk_units += c.units;
            self.counters.walk_uses += c.uses;
        }
        let sides = cone.scoped.sides;
        for side in [sides.old, sides.new] {
            let tree = side.tree.clone();
            let macros = side.world.macros;
            if !self.held.iter().any(|(t, m, _)| *t == tree && *m == macros) {
                self.hold(tree, Load::Side(Box::new(side)));
            }
        }
    }
}

/// With this variable set and not empty, a command that succeeds prints its I/O counters to
/// stderr, after `--stats`. They are deterministic for the same store contents and arguments.
const COUNTERS_ENV: &str = "NANOANALYZER_COUNTERS";

/// Version of the JSON output schema. A change that removes or renames a field, or changes a
/// value's meaning, increments it.
pub const JSON_VERSION: u32 = 2;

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
                    write!(out, "  ~ {} [{}]", label(new), c.parts().join(", "))?;
                    if old.signature != new.signature {
                        write!(out, "  `{}` -> `{}`", old.signature, new.signature)?;
                    }
                    writeln!(out, "  :{}{}", new.line, origin(new))?;
                }
                Change::Moved { from, old, new, .. } => {
                    write!(out, "  > {}", label(new))?;
                    let parts = c.parts();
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
                    write!(out, "  ~ use {} [{}]", use_text(new), c.parts().join(", "))?;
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
                        js_list(c.parts())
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
                        js_list(c.parts())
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
                        js_list(c.parts())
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

/// A reached or changed unit of one side: `item  (kind, path:line)`.
fn unit_text(side: &Side, unit: u32) -> String {
    format!(
        "{}  ({}, {}:{})",
        side.unit_path(unit),
        side.unit(unit).kind.as_str(),
        side.path_of(unit),
        side.unit_line(unit)
    )
}

fn unit_json(side: &Side, unit: u32) -> String {
    format!(
        "\"item\":{},\"kind\":{},\"path\":{},\"line\":{}",
        js(side.unit_path(unit)),
        js(side.unit(unit).kind.as_str()),
        js(side.path_of(unit)),
        side.unit_line(unit)
    )
}

/// The sides of a selection with their seeds and what their walks reached: the old one,
/// then the new one.
fn impact_sides(s: &Selection) -> [(&Side, &[impact::Seed], &impact::Reached, &'static str); 2] {
    let scoped = &s.cone.scoped;
    [
        (&scoped.sides.old, &scoped.old_seeds, &s.cone.old, "old"),
        (&scoped.sides.new, &scoped.new_seeds, &s.cone.new, "new"),
    ]
}

/// The units of one side that reach a change and are not changed themselves, the certain
/// ones first, then by file and place.
fn reached_units(reached: &impact::Reached, seeds: &[impact::Seed]) -> Vec<u32> {
    let mut units: Vec<u32> = (0..reached.level.len() as u32)
        .filter(|&u| reached.level[u as usize] != Level::No)
        .filter(|u| seeds.binary_search_by_key(u, |s| s.unit).is_err())
        .collect();
    units.sort_by_key(|&u| (reached.level[u as usize] != Level::Certain, u));
    units
}

/// The paths of the units that the new side's walk reached or that changed, sorted: an
/// old-side unit with one of these is shown once, on the new side.
fn new_paths(s: &Selection) -> Vec<String> {
    let [_, (side, _, reached, _)] = impact_sides(s);
    let mut paths: Vec<String> = (0..reached.level.len() as u32)
        .filter(|&u| reached.level[u as usize] != Level::No)
        .map(|u| side.unit_path(u).to_string())
        .collect();
    paths.sort_unstable();
    paths.dedup();
    paths
}

fn impact_stats(s: &Selection, ix: &Index<GitSource>, json: bool) -> String {
    let [
        (old, old_seeds, old_reached, _),
        (new, new_seeds, new_reached, _),
    ] = impact_sides(s);
    let count = |r: &impact::Reached| r.level.iter().filter(|l| **l != Level::No).count();
    let c = [old_reached.counters, new_reached.counters];
    let sum = |f: fn(&impact::Counters) -> u64| f(&c[0]) + f(&c[1]);
    let (f, m) = (ix.fact_stats, ix.mark_stats);
    let census = s.census();
    let rows = [
        ("units", u64::from(old.units()) + u64::from(new.units())),
        ("seeds", (old_seeds.len() + new_seeds.len()) as u64),
        ("reached", (count(old_reached) + count(new_reached)) as u64),
        ("names", sum(|c| c.names)),
        ("tokens", sum(|c| c.tokens)),
        ("sites", sum(|c| c.sites)),
        ("edges", sum(|c| c.edges)),
        ("facts_parsed", f.parsed),
        ("facts_reused", f.reused),
        ("marks_parsed", m.parsed),
        ("marks_reused", m.reused),
        ("tests_known", census.tests),
        ("tests_selected", census.selected),
    ];
    if json {
        let rows: Vec<String> = rows.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect();
        let why: Vec<String> = census
            .causes
            .iter()
            .map(|(k, v)| format!("{}:{v}", js(k)))
            .collect();
        return format!("{{{},\"why\":{{{}}}}}", rows.join(","), why.join(","));
    }
    let rows: Vec<String> = rows.iter().map(|(k, v)| format!("{k} {v}")).collect();
    let why: Vec<String> = census
        .causes
        .iter()
        .map(|(k, v)| format!("{k} {v}"))
        .collect();
    format!(
        "impact: {}\nwhy: {}",
        rows.join(", ").replace('_', " "),
        why.join(", ")
    )
}

fn write_widened_text(out: &mut impl Write, s: &Selection) -> io::Result<()> {
    if let Some(widen) = &s.all {
        writeln!(out, "every package:\n  {}", widen.text())?;
    }
    if !s.whole.is_empty() {
        writeln!(out, "whole packages:")?;
    }
    for w in &s.whole {
        writeln!(out, "  {}  {}", w.package, w.widen.text())?;
    }
    Ok(())
}

fn write_impact_text(out: &mut impl Write, from: &str, to: &str, s: &Selection) -> io::Result<()> {
    let sides = impact_sides(s);
    let known = new_paths(s);
    let seen = |side: &Side, unit: u32, tag: &str| {
        tag == "old"
            && known
                .binary_search_by(|k| k.as_str().cmp(side.unit_path(unit)))
                .is_ok()
    };
    let mut changed = Vec::new();
    let mut lines = Vec::new();
    let (mut certain, mut possible) = (0, 0);
    for (side, seeds, reached, tag) in sides {
        let before = if tag == "old" {
            "  (before the change)"
        } else {
            ""
        };
        for seed in seeds.iter().filter(|x| !seen(side, x.unit, tag)) {
            let why = seed.why.as_str();
            changed.push(format!("  {}  {why}{before}", unit_text(side, seed.unit)));
        }
        for unit in reached_units(reached, seeds) {
            if seen(side, unit, tag) {
                continue;
            }
            let level = match reached.level[unit as usize] {
                Level::Certain => {
                    certain += 1;
                    "certain "
                }
                _ => {
                    possible += 1;
                    "possible"
                }
            };
            lines.push(format!("  {level}  {}{before}", unit_text(side, unit)));
            let next = reached.next[unit as usize];
            lines.push(format!(
                "      -> {}  {}",
                side.unit_path(next),
                impact::step_text(side, unit, reached.step[unit as usize])
            ));
        }
    }
    writeln!(
        out,
        "# impact {from}..{to}: {} changed, {} reach a change ({certain} certain, {possible} possible)",
        changed.len(),
        certain + possible
    )?;
    if !changed.is_empty() {
        writeln!(out, "changed:")?;
    }
    for line in changed {
        writeln!(out, "{line}")?;
    }
    if !lines.is_empty() {
        writeln!(out, "reach a change:")?;
    }
    for line in lines {
        writeln!(out, "{line}")?;
    }
    write_widened_text(out, s)
}

fn widened_json(s: &Selection) -> String {
    let whole: Vec<String> = s
        .whole
        .iter()
        .map(|w| {
            format!(
                "{{\"package\":{},\"reason\":{}}}",
                js(&w.package),
                js(&w.widen.text())
            )
        })
        .collect();
    format!(
        "\"all\":{},\"whole\":[{}]",
        s.all.as_ref().map_or("null".into(), |w| js(&w.text())),
        whole.join(",")
    )
}

fn write_impact_json(
    out: &mut impl Write,
    from: &str,
    to: &str,
    s: &Selection,
    ix: &Index<GitSource>,
) -> io::Result<()> {
    let known = new_paths(s);
    let (mut changed, mut reach) = (Vec::new(), Vec::new());
    for (side, seeds, reached, tag) in impact_sides(s) {
        let seen = |unit: u32| {
            tag == "old"
                && known
                    .binary_search_by(|k| k.as_str().cmp(side.unit_path(unit)))
                    .is_ok()
        };
        for seed in seeds.iter().filter(|x| !seen(x.unit)) {
            changed.push(format!(
                "{{{},\"why\":{},\"side\":\"{tag}\"}}",
                unit_json(side, seed.unit),
                js(seed.why.as_str())
            ));
        }
        for unit in reached_units(reached, seeds)
            .into_iter()
            .filter(|&u| !seen(u))
        {
            let certain = reached.level[unit as usize] == Level::Certain;
            reach.push(format!(
                "{{{},\"certain\":{certain},\"side\":\"{tag}\",\"next\":{},\"step\":{}}}",
                unit_json(side, unit),
                js(side.unit_path(reached.next[unit as usize])),
                js(&impact::step_text(side, unit, reached.step[unit as usize]))
            ));
        }
    }
    writeln!(
        out,
        "{{\"version\":{JSON_VERSION},\"command\":\"impact\",\"from\":{},\"to\":{},\"changed\":[{}],\"reached\":[{}],{},\"stats\":{}}}",
        js(from),
        js(to),
        changed.join(","),
        reach.join(","),
        widened_json(s),
        impact_stats(s, ix, true)
    )
}

/// How a pick selects: the word and the name.
fn what_parts(what: &What) -> (&'static str, &str) {
    match what {
        What::All => ("all", ""),
        What::Under(m) => ("under", m),
        What::Test(n) => ("test", n),
    }
}

fn write_tests_text(
    out: &mut impl Write,
    from: &str,
    to: &str,
    s: &Selection,
    narrowed: Option<&coverage::Narrowed>,
) -> io::Result<()> {
    let dropped = narrowed.map_or(&[][..], |n| &n.dropped);
    let certain = s.picks.iter().filter(|p| p.certain).count();
    writeln!(
        out,
        "# tests {from}..{to}: {} selected ({certain} certain, {} possible), {} whole packages{}",
        s.picks.len(),
        s.picks.len() - certain,
        s.whole.len(),
        if s.all.is_some() {
            ", every package"
        } else {
            ""
        }
    )?;
    for group in s
        .picks
        .chunk_by(|a, b| (&a.package, &a.bin) == (&b.package, &b.bin))
    {
        writeln!(out, "{}  {}", group[0].package, group[0].bin.text())?;
        for p in group {
            let level = if p.certain { "certain " } else { "possible" };
            writeln!(out, "  {level}  {}  {}", p.what.text(), p.place)?;
            writeln!(out, "      {}", p.reason)?;
        }
    }
    write_widened_text(out, s)?;
    if let Some(n) = narrowed {
        n.write_text(out)?;
    }
    writeln!(out, "run:")?;
    writeln!(
        out,
        "  cargo nextest run -E '{}'",
        s.nextest_without(dropped)
    )?;
    for c in s.cargo_without(dropped) {
        writeln!(out, "  {c}")?;
    }
    Ok(())
}

fn write_tests_json(
    out: &mut impl Write,
    from: &str,
    to: &str,
    s: &Selection,
    narrowed: Option<&coverage::Narrowed>,
    ix: &Index<GitSource>,
) -> io::Result<()> {
    let dropped = narrowed.map_or(&[][..], |n| &n.dropped);
    let tests: Vec<String> = s
        .picks
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let (select, name) = what_parts(&p.what);
            let gone = match dropped.get(i) {
                Some(d) => format!(",\"dropped\":{}", js_list(d.clone())),
                None => String::new(),
            };
            format!(
                "{{\"package\":{},\"target\":{},\"select\":\"{select}\",\"name\":{},\"certain\":{},\"place\":{},\"reason\":{}{gone}}}",
                js(&p.package),
                js(&p.bin.text()),
                js(name),
                p.certain,
                js(&p.place),
                js(&p.reason)
            )
        })
        .collect();
    let coverage = narrowed.map_or(String::new(), |n| format!("\"coverage\":{},", n.json()));
    writeln!(
        out,
        "{{\"version\":{JSON_VERSION},\"command\":\"tests\",\"from\":{},\"to\":{},\"tests\":[{}],{},{coverage}\"nextest\":{},\"cargo\":{},\"stats\":{}}}",
        js(from),
        js(to),
        tests.join(","),
        widened_json(s),
        js(&s.nextest_without(dropped)),
        js_list(s.cargo_without(dropped)),
        impact_stats(s, ix, true)
    )
}

/// Whether the manifest's bump covers what the changes need: `None` if the versions are not
/// `x.y.z`.
fn bump_enough(r: &api::CrateReport) -> Option<bool> {
    r.bumped().map(|b| b >= r.needed())
}

fn write_api_text(out: &mut impl Write, reports: &[api::CrateReport]) -> io::Result<()> {
    let mut counts = [0usize; 3];
    for r in reports {
        let v = |v: &Option<String>| v.clone().unwrap_or_else(|| "?".to_string());
        let what = match r.presence {
            api::Presence::Added => "added".to_string(),
            api::Presence::Removed => "removed".to_string(),
            api::Presence::Both => format!("needs {}", r.needed().as_str()),
        };
        let manifest = match (r.bumped(), bump_enough(r), r.unknown()) {
            (None, ..) => "manifest versions are not x.y.z".to_string(),
            (Some(b), Some(true), 0) => format!("manifest bump {}: enough", b.as_str()),
            (Some(b), Some(true), _) if r.needed() == api::Bump::Major => {
                format!("manifest bump {}: enough", b.as_str())
            }
            (Some(b), Some(true), n) => {
                format!(
                    "manifest bump {}: enough unless one of {n} unknown changes breaks",
                    b.as_str()
                )
            }
            (Some(b), _, _) => format!("manifest bump {}: too small", b.as_str()),
        };
        writeln!(
            out,
            "{} {} -> {}: {what}; {manifest}",
            r.name,
            v(&r.old_version),
            v(&r.new_version)
        )?;
        for f in &r.findings {
            counts[f.class as usize] += 1;
            writeln!(
                out,
                "  {:<8} {:<11} {}  {}: {}",
                f.class.as_str(),
                f.kind,
                f.path,
                f.rule,
                f.detail
            )?;
        }
    }
    writeln!(
        out,
        "# {} crates: {} major, {} minor, {} unknown",
        reports.len(),
        counts[0],
        counts[1],
        counts[2]
    )
}

fn write_api_json(
    out: &mut impl Write,
    from: &str,
    to: &str,
    reports: &[api::CrateReport],
    ix: &Index<GitSource>,
) -> io::Result<()> {
    let opt = |v: &Option<String>| v.as_deref().map_or("null".to_string(), js);
    let crates: Vec<String> = reports
        .iter()
        .map(|r| {
            let changes: Vec<String> = r
                .findings
                .iter()
                .map(|f| {
                    format!(
                        "{{\"class\":\"{}\",\"kind\":{},\"path\":{},\"rule\":\"{}\",\"detail\":{}}}",
                        f.class.as_str(),
                        js(f.kind),
                        js(&f.path),
                        f.rule,
                        js(&f.detail)
                    )
                })
                .collect();
            let presence = match r.presence {
                api::Presence::Both => "both",
                api::Presence::Added => "added",
                api::Presence::Removed => "removed",
            };
            format!(
                "{{\"name\":{},\"package\":{},\"presence\":\"{presence}\",\"old_version\":{},\"new_version\":{},\"needed\":\"{}\",\"bumped\":{},\"enough\":{},\"unknown\":{},\"items\":[{},{}],\"changes\":[{}]}}",
                js(&r.name),
                js(&r.package),
                opt(&r.old_version),
                opt(&r.new_version),
                r.needed().as_str(),
                r.bumped().map_or("null".to_string(), |b| format!("\"{}\"", b.as_str())),
                bump_enough(r).map_or("null".to_string(), |b| b.to_string()),
                r.unknown(),
                r.old_items,
                r.new_items,
                changes.join(",")
            )
        })
        .collect();
    let (f, a) = (ix.fact_stats, ix.api_stats);
    writeln!(
        out,
        "{{\"version\":{JSON_VERSION},\"command\":\"api\",\"from\":{},\"to\":{},\"crates\":[{}],\"stats\":{{\"facts_parsed\":{},\"facts_reused\":{},\"api_parsed\":{},\"api_reused\":{}}}}}",
        js(from),
        js(to),
        crates.join(","),
        f.parsed,
        f.reused,
        a.parsed,
        a.reused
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
