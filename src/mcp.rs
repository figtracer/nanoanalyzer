//! `nanoanalyzer mcp`: the commands as tools of a Model Context Protocol server (spec
//! 2025-06-18) on stdin and stdout. One JSON-RPC message per line; one request is answered
//! before the next is read, on one thread. A tool call builds the same [`Request`] as the
//! command line and runs it through [`Session::respond`], so a tool gives the command's answer.
//!
//! The session moves through three states: [`Uninitialized`] until `initialize`, [`Ready`]
//! until the end of input, then closed. The process keeps store records and loaded revisions
//! in memory between calls (see [`CACHE_BYTES`] and [`REVISIONS`]).

use std::{
    ffi::OsString,
    io::{self, BufRead, Write},
    panic::{AssertUnwindSafe, catch_unwind},
};

use crate::{
    cli::{Command, Request, Session},
    context::DEFAULT_BUDGET,
    json::{self, Value, js},
    macros::Macros,
};

/// The bytes of store records that a server keeps in memory.
pub const CACHE_BYTES: usize = 256 << 20;

/// The loaded revisions that a server keeps in memory: the resolver's world, and the marks
/// that `impact`, `tests` and `context` walk.
pub const REVISIONS: usize = 2;

/// The protocol versions served, newest first. A client that asks for another one gets the
/// newest.
pub const PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// The longest message read, in bytes. A longer line is answered with a parse error and
/// skipped.
pub const MAX_MESSAGE: usize = 16 << 20;

/// JSON-RPC error codes.
const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
/// A request other than `initialize` or `ping` before `initialize`.
const NOT_INITIALIZED: i32 = -32002;

/// Before `initialize`.
pub struct Uninitialized {
    session: Session,
}

/// After `initialize`: tools can be listed and called.
pub struct Ready {
    session: Session,
}

enum State {
    Uninitialized(Uninitialized),
    Ready(Ready),
}

/// A message's id: a string or a number, as written. Notifications have none.
type Id = Value;

/// The answer to one request.
enum Reply {
    Result(String),
    Error(i32, String),
}

impl Uninitialized {
    pub fn new(session: Session) -> Uninitialized {
        Uninitialized { session }
    }

    /// `initialize`: picks the protocol version and moves to [`Ready`]. Without a version,
    /// stays.
    fn initialize(self, params: Option<&Value>) -> (State, Reply) {
        let Some(asked) = params
            .and_then(|p| p.get("protocolVersion"))
            .and_then(Value::as_str)
        else {
            let msg = "initialize needs params.protocolVersion".to_string();
            return (
                State::Uninitialized(self),
                Reply::Error(INVALID_PARAMS, msg),
            );
        };
        let version = PROTOCOLS
            .iter()
            .find(|v| **v == asked)
            .unwrap_or(&PROTOCOLS[0]);
        let result = format!(
            "{{\"protocolVersion\":\"{version}\",\"capabilities\":{{\"tools\":{{\"listChanged\":false}}}},\
             \"serverInfo\":{{\"name\":\"nanoanalyzer\",\"version\":\"{}\"}},\"instructions\":{}}}",
            env!("CARGO_PKG_VERSION"),
            js(INSTRUCTIONS)
        );
        let ready = Ready {
            session: self.session,
        };
        (State::Ready(ready), Reply::Result(result))
    }
}

const INSTRUCTIONS: &str = "Rust code intelligence for this repository at any git revision, \
with no build. Start with `context` to edit an item. Text answers are cut to `budget` tokens \
(4 bytes each); a cut ends with a line that starts with `# budget: cut`.";

impl Ready {
    fn tools_call(&mut self, params: Option<&Value>) -> Reply {
        let Some(name) = params.and_then(|p| p.get("name")).and_then(Value::as_str) else {
            return Reply::Error(INVALID_PARAMS, "tools/call needs params.name".into());
        };
        let empty = Value::Object(Vec::new());
        let args = params.and_then(|p| p.get("arguments")).unwrap_or(&empty);
        if !matches!(args, Value::Object(_)) {
            return Reply::Error(INVALID_PARAMS, "arguments must be an object".into());
        }
        let request = match request(name, args) {
            Ok(r) => r,
            Err(e) => return Reply::Error(INVALID_PARAMS, e),
        };
        let mut out = Vec::new();
        let session = &mut self.session;
        let ran = catch_unwind(AssertUnwindSafe(|| session.respond(&request, &mut out)));
        let (text, failed) = match ran {
            Ok(Ok(())) => (String::from_utf8_lossy(&out).into_owned(), false),
            Ok(Err(e)) => (format!("nanoanalyzer: {e}"), true),
            Err(_) => {
                // What the session held may be half updated: start a new one.
                if let Ok(s) = Session::open(&self.session.repo, CACHE_BYTES, REVISIONS) {
                    self.session = s;
                }
                (
                    "nanoanalyzer: internal error; see the server's stderr".into(),
                    true,
                )
            }
        };
        Reply::Result(format!(
            "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"isError\":{failed}}}",
            js(&text)
        ))
    }
}

impl State {
    /// Handles one request or notification. Returns the next state and the answer, if the
    /// message has an id.
    fn handle(self, method: &str, params: Option<&Value>) -> (State, Reply) {
        match (self, method) {
            (s, "ping") => (s, Reply::Result("{}".into())),
            (State::Uninitialized(u), "initialize") => u.initialize(params),
            (s @ State::Uninitialized(_), m) => {
                let msg = format!("`{m}` before initialize");
                (s, Reply::Error(NOT_INITIALIZED, msg))
            }
            (s @ State::Ready(_), "initialize") => (
                s,
                Reply::Error(INVALID_REQUEST, "already initialized".into()),
            ),
            (s @ State::Ready(_), "tools/list") => (s, Reply::Result(tools_list())),
            (State::Ready(mut r), "tools/call") => {
                let reply = r.tools_call(params);
                (State::Ready(r), reply)
            }
            (s, m) => (
                s,
                Reply::Error(METHOD_NOT_FOUND, format!("no method `{m}`")),
            ),
        }
    }
}

/// Serves until the end of `input`.
pub fn serve(session: Session, mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut state = State::Uninitialized(Uninitialized::new(session));
    while let Some(line) = read_message(&mut input)? {
        let (next, answer) = message(state, line);
        state = next;
        if let Some(answer) = answer {
            output.write_all(answer.as_bytes())?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
    Ok(())
}

/// One line of input: its text, or that it was longer than [`MAX_MESSAGE`] or not UTF-8.
enum Line {
    Text(String),
    Bad(&'static str),
}

/// Reads one line, without its end. `None` at the end of input. Empty lines are skipped.
fn read_message(input: &mut impl BufRead) -> io::Result<Option<Line>> {
    loop {
        let mut buf = Vec::new();
        let mut long = false;
        let mut any = false;
        loop {
            let chunk = input.fill_buf()?;
            if chunk.is_empty() {
                break;
            }
            any = true;
            let (take, done) = match chunk.iter().position(|&b| b == b'\n') {
                Some(i) => (i, true),
                None => (chunk.len(), false),
            };
            if buf.len() + take > MAX_MESSAGE {
                long = true;
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
            input.consume(take + usize::from(done));
            if done {
                break;
            }
        }
        if !any {
            return Ok(None);
        }
        if long {
            return Ok(Some(Line::Bad("message longer than 16 MiB")));
        }
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        if buf.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        return Ok(Some(match String::from_utf8(buf) {
            Ok(text) => Line::Text(text),
            Err(_) => Line::Bad("message is not UTF-8"),
        }));
    }
}

/// Handles one line. Returns the next state and the line to write back, if any.
fn message(state: State, line: Line) -> (State, Option<String>) {
    let text = match line {
        Line::Text(t) => t,
        Line::Bad(why) => return (state, Some(error(&Value::Null, PARSE_ERROR, why))),
    };
    let msg = match json::parse(&text) {
        Ok(v) => v,
        Err(e) => {
            let reply = error(&Value::Null, PARSE_ERROR, &format!("parse error: {e}"));
            return (state, Some(reply));
        }
    };
    let invalid = |id: &Value, why: &str| Some(error(id, INVALID_REQUEST, why));
    if matches!(msg, Value::Array(_)) {
        return (state, invalid(&Value::Null, "batches are not supported"));
    }
    let id = msg.get("id");
    let id_ok = matches!(id, None | Some(Value::String(_) | Value::Number(_)));
    let reply_id = id.filter(|_| id_ok).unwrap_or(&Value::Null);
    if !matches!(msg, Value::Object(_))
        || msg.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || !id_ok
    {
        return (state, invalid(reply_id, "not a JSON-RPC 2.0 request"));
    }
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        // A response from the client, or a message without a method.
        return match id {
            Some(id) if msg.get("result").is_none() && msg.get("error").is_none() => {
                (state, invalid(id, "no method"))
            }
            _ => (state, None),
        };
    };
    let params = msg.get("params");
    if params.is_some_and(|p| !matches!(p, Value::Object(_) | Value::Array(_))) {
        return (
            state,
            id.and_then(|id| invalid(id, "params must be an object")),
        );
    }
    let Some(id) = id else {
        // A notification: `notifications/initialized`, `notifications/cancelled` and any
        // other need no answer, and a call is never running when one arrives.
        return (state, None);
    };
    let (state, reply) = state.handle(method, params);
    let line = match reply {
        Reply::Result(r) => format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{r}}}",
            id.to_json()
        ),
        Reply::Error(code, why) => error(id, code, &why),
    };
    (state, Some(line))
}

fn error(id: &Id, code: i32, message: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":{code},\"message\":{}}}}}",
        id.to_json(),
        js(message)
    )
}

/// One argument of a tool: name, JSON type, whether it is required, and what it is.
type Arg = (&'static str, &'static str, bool, &'static str);

const REV: Arg = ("rev", "string", false, "git revision; default HEAD");

/// The argument of every tool that asks for expanded macro calls.
const MACROS: Arg = (
    "macros",
    "boolean",
    false,
    "expand the calls of the repository's macro_rules!, so that what they write resolves; \
     slower on a cold store; default false",
);
const ITEM: Arg = (
    "item",
    "string",
    true,
    "a name or the end of a path: `run`, `Type::new`, `krate::module::run`",
);
const RANGE: Arg = (
    "range",
    "string",
    true,
    "`<from>..<to>`, `<a>...<b>` from the merge base, or `<from>` against the working tree",
);

/// The tools: name, the command it runs, what it answers, and its arguments. Every tool also
/// takes `format` and `budget`.
const TOOLS: &[(&str, &str, &[Arg])] = &[
    (
        "context",
        "What an edit of an item needs. First a brief answer: its signature, its direct \
         callers and callees as signatures, and the tests that reach it, with a line that \
         counts the rest. `part` gives one part in full.",
        &[
            REV,
            (
                "target",
                "string",
                true,
                "an item (`Type::new`), `<path>:<line>`, or `<from>..<to>` for the items a \
                 range changed (then `rev` is not used)",
            ),
            (
                "part",
                "string",
                false,
                "`source`, `callers`, `callees`, `tests`, `history` or `all` in full, cut to \
                 `budget` (default 4000, all 8000); without it the brief (default budget 800)",
            ),
        ],
    ),
    (
        "defs",
        "Definitions of a name, ranked (heuristic); with `at`, what the name resolves to there \
         (exact).",
        &[
            REV,
            (
                "name",
                "string",
                true,
                "a name, or a qualified one: `net::Config`",
            ),
            ("from", "string", false, "rank from this file's imports"),
            ("at", "string", false, "`<path>:<line>[:<col>]`"),
        ],
    ),
    (
        "refs",
        "Files and lines that mention an identifier (syntactic); with `resolved`, the references \
         resolved to each definition (exact).",
        &[
            REV,
            (
                "name",
                "string",
                true,
                "an identifier, or an item with `resolved`",
            ),
            ("resolved", "boolean", false, "resolve the references"),
        ],
    ),
    (
        "callers",
        "Calls resolved to an item, with the item around each; sites with no exact answer are \
         listed with the reason.",
        &[REV, ITEM],
    ),
    (
        "callees",
        "Calls inside an item, each resolved, external, or unknown with the reason.",
        &[REV, ITEM],
    ),
    (
        "outline",
        "Items of one file with line, nesting, signature and first doc line.",
        &[REV, ("path", "string", true, "a .rs file")],
    ),
    (
        "symbols",
        "Items whose name matches: exact, prefix, substring, then subsequence.",
        &[
            REV,
            ("query", "string", true, "part of a name"),
            ("limit", "integer", false, "most items listed; default 100"),
        ],
    ),
    (
        "item_diff",
        "Items added, removed or changed between two revisions, by file, with what changed: \
         signature, body, or docs and attributes.",
        &[
            ("from", "string", true, "git revision"),
            ("to", "string", true, "git revision"),
        ],
    ),
    (
        "impact",
        "The items that can reach a changed item, each with its first step there, certain or \
         possible.",
        &[RANGE],
    ),
    (
        "tests",
        "The tests that can reach a changed item, with a nextest filter and cargo commands.",
        &[RANGE],
    ),
    (
        "api",
        "The public API changes of each library crate between two revisions: each major, minor \
         or unknown by a named semver rule, and the version bump they need against the \
         manifest's.",
        &[RANGE],
    ),
    (
        "history",
        "The commits that changed an item, newest first: its signature, body or attributes, a \
         rename in its file, a move from another file, its addition.",
        &[
            REV,
            (
                "target",
                "string",
                true,
                "an item (`Type::new`) or `<path>:<line>`",
            ),
        ],
    ),
    (
        "swarm",
        "Where branches off one base change the same items, and a merge order.",
        &[
            ("base", "string", true, "the base revision"),
            ("refs", "array", false, "branches or revisions"),
            (
                "patterns",
                "array",
                false,
                "`git for-each-ref` patterns: `refs/heads/agent/*`",
            ),
        ],
    ),
];

fn tools_list() -> String {
    let tools: Vec<String> = TOOLS
        .iter()
        .map(|(name, description, args)| {
            let common: [Arg; 3] = [
                (
                    "format",
                    "string",
                    false,
                    "`text` (default) or `json`; json is not cut to the budget, except for context",
                ),
                (
                    "budget",
                    "integer",
                    false,
                    "tokens of text to return, 4 bytes each; default 8000, for context see `part`",
                ),
                MACROS,
            ];
            let all: Vec<&Arg> = args.iter().chain(&common).collect();
            let props: Vec<String> = all
                .iter()
                .map(|(n, ty, _, what)| {
                    let items = match *ty {
                        "array" => ",\"items\":{\"type\":\"string\"}",
                        _ => "",
                    };
                    format!(
                        "{}:{{\"type\":\"{ty}\"{items},\"description\":{}}}",
                        js(n),
                        js(what)
                    )
                })
                .collect();
            let required: Vec<String> = all.iter().filter(|a| a.2).map(|a| js(a.0)).collect();
            format!(
                "{{\"name\":\"{name}\",\"description\":{},\"inputSchema\":{{\"type\":\"object\",\
                 \"properties\":{{{}}},\"required\":[{}],\"additionalProperties\":false}},\
                 \"annotations\":{{\"readOnlyHint\":true,\"openWorldHint\":false}}}}",
                js(description),
                props.join(","),
                required.join(",")
            )
        })
        .collect();
    format!("{{\"tools\":[{}]}}", tools.join(","))
}

/// The request that a tool call runs, or why its arguments are wrong.
pub fn request(tool: &str, args: &Value) -> Result<Request, String> {
    let Some((_, _, spec)) = TOOLS.iter().find(|t| t.0 == tool) else {
        return Err(format!("no tool `{tool}`"));
    };
    let Value::Object(members) = args else {
        return Err("arguments must be an object".into());
    };
    for (k, v) in members {
        let ty = spec
            .iter()
            .chain(&[
                ("format", "string", false, ""),
                ("budget", "integer", false, ""),
                MACROS,
            ])
            .find(|a| a.0 == k)
            .map(|a| a.1)
            .ok_or_else(|| format!("`{tool}` has no argument `{k}`"))?;
        let ok = match (ty, v) {
            ("string", Value::String(_)) | ("boolean", Value::Bool(_)) => true,
            ("integer", v) => v.as_u64().is_some(),
            ("array", Value::Array(items)) => items.iter().all(|i| i.as_str().is_some()),
            _ => false,
        };
        if !ok {
            return Err(format!("`{k}` must be of type {ty}"));
        }
    }
    for a in spec.iter().filter(|a| a.2) {
        if args.get(a.0).is_none() {
            return Err(format!("`{tool}` needs `{}`", a.0));
        }
    }
    let s = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
    let list = |k: &str| -> Vec<String> {
        match args.get(k) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|i| i.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    };
    let req = |k: &str| s(k).expect("required arguments checked");
    let rev = || OsString::from(s("rev").unwrap_or_else(|| "HEAD".into()));
    let json = match s("format").as_deref() {
        None | Some("text") => false,
        Some("json") => true,
        Some(f) => return Err(format!("`format` is `text` or `json`, not `{f}`")),
    };
    let budget = match args.get("budget").and_then(Value::as_u64) {
        Some(n) => Some(usize::try_from(n).unwrap_or(usize::MAX)),
        None if json || tool == "context" => None,
        None => Some(DEFAULT_BUDGET),
    };
    let command = match tool {
        "context" => {
            let target = req("target");
            let rev = match crate::context::Target::parse(&target) {
                crate::context::Target::Range(_, to) => OsString::from(to),
                _ => rev(),
            };
            let part = match s("part") {
                None => crate::context::Part::Brief,
                Some(p) => crate::context::Part::parse(&p).ok_or_else(|| {
                    format!("`part` is one of: brief, {}", crate::context::Part::NAMES)
                })?,
            };
            Command::Context { rev, target, part }
        }
        "defs" => match s("at") {
            Some(at) => Command::DefAt {
                rev: rev(),
                name: req("name"),
                at,
            },
            None => Command::Defs {
                rev: rev(),
                name: req("name"),
                from: s("from"),
            },
        },
        "refs" if args.get("resolved") == Some(&Value::Bool(true)) => Command::Resolved {
            rev: rev(),
            item: req("name"),
        },
        "refs" => Command::Refs {
            rev: rev(),
            ident: req("name"),
        },
        "callers" => Command::Callers {
            rev: rev(),
            item: req("item"),
        },
        "callees" => Command::Callees {
            rev: rev(),
            item: req("item"),
        },
        "outline" => Command::Outline {
            rev: rev(),
            path: req("path"),
        },
        "symbols" => Command::Symbols {
            rev: rev(),
            query: req("query"),
            limit: args
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(100, |n| usize::try_from(n).unwrap_or(usize::MAX)),
        },
        "item_diff" => Command::ItemDiff {
            from: req("from").into(),
            to: req("to").into(),
        },
        "impact" => Command::Impact {
            range: vec![req("range")],
        },
        "tests" => Command::Tests {
            range: vec![req("range")],
            coverage: None,
        },
        "api" => Command::Api {
            range: vec![req("range")],
        },
        "history" => Command::History {
            rev: rev(),
            target: req("target"),
        },
        "swarm" => {
            let (refs, patterns) = (list("refs"), list("patterns"));
            if refs.is_empty() && patterns.is_empty() {
                return Err("`swarm` needs `refs` or `patterns`".into());
            }
            Command::Swarm {
                base: req("base"),
                refs,
                patterns,
            }
        }
        _ => unreachable!("listed in TOOLS"),
    };
    let macros = match args.get("macros") {
        Some(Value::Bool(true)) => Macros::On,
        _ => Macros::Off,
    };
    Request {
        command,
        json,
        stats: false,
        macros,
        budget,
    }
    .check()
    .map_err(|e| e.to_string())
}
