//! `nanoanalyzer mcp`: conformance over stdio with real JSON-RPC messages, and `context`.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use nanoanalyzer::{
    budget::{MARKER, tokens},
    json::{Value, parse},
};
use tempfile::TempDir;

const MANIFEST: &str = "[package]\nname = \"k\"\nedition = \"2021\"\n";

const LIB: &str = "pub struct Shape {
    pub w: u32,
}

/// Doubles.
pub fn helper(s: &Shape) -> u32 {
    s.w * 2
}

pub fn run() -> u32 {
    helper(&Shape { w: 1 })
}

pub fn outer() -> u32 {
    run()
}

#[cfg(test)]
mod tests {
    #[test]
    fn uses_outer() {
        assert_eq!(super::outer(), 2);
    }
}
";

struct Repo {
    dir: TempDir,
    store: TempDir,
}

impl Repo {
    /// A crate with two commits: `LIB`, then a new body of `helper`.
    fn new() -> Repo {
        let repo = Repo {
            dir: TempDir::new().unwrap(),
            store: TempDir::new().unwrap(),
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.commit(&[("Cargo.toml", MANIFEST), ("src/lib.rs", LIB)], "first");
        let edited = LIB.replace("s.w * 2", "s.w + s.w");
        repo.commit(&[("src/lib.rs", &edited)], "helper: add");
        repo
    }

    fn commit(&self, files: &[(&str, &str)], message: &str) {
        for (path, text) in files {
            let p = self.dir.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.dir.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// The command's standard output; it must succeed.
    fn cli(&self, args: &[&str]) -> String {
        let out = self.command().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"));
        c.arg("-C")
            .arg(self.dir.path())
            .env("NANOANALYZER_STORE", self.store.path())
            .env_remove("NANOANALYZER_COUNTERS");
        c
    }

    fn server(&self) -> Server {
        Server::start(self.command())
    }
}

/// A running server, driven one line at a time.
struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Server {
    fn start(mut command: Command) -> Server {
        let mut child = command
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Server {
            stdin: child.stdin.take(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            next_id: 1,
        }
    }

    /// Sends one line as it is.
    fn send(&mut self, line: &[u8]) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(line).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }

    /// The next line of output, parsed.
    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        assert!(line.ends_with('\n'), "server closed its output: {line:?}");
        assert_eq!(line.matches('\n').count(), 1, "one message per line");
        parse(line.trim_end()).unwrap_or_else(|e| panic!("{e}: {line}"))
    }

    /// Sends a line and reads the answer.
    fn ask(&mut self, line: &str) -> Value {
        self.send(line.as_bytes());
        self.read()
    }

    /// A request with a new id; checks that the answer has that id.
    fn request(&mut self, method: &str, params: &str) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let answer = self.ask(&format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"{method}\",\"params\":{params}}}"
        ));
        assert_eq!(answer.get("jsonrpc"), Some(&Value::String("2.0".into())));
        assert_eq!(
            answer.get("id").and_then(Value::as_u64),
            Some(id),
            "{answer:?}"
        );
        answer
    }

    fn initialize(&mut self) -> Value {
        let answer = self.request(
            "initialize",
            r#"{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}"#,
        );
        self.send(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        answer
    }

    /// A tool call: its text, and whether it is an error.
    fn call(&mut self, tool: &str, args: &str) -> (String, bool) {
        let answer = self.request(
            "tools/call",
            &format!("{{\"name\":\"{tool}\",\"arguments\":{args}}}"),
        );
        let result = answer.get("result").unwrap_or_else(|| panic!("{answer:?}"));
        let Some(Value::Array(content)) = result.get("content") else {
            panic!("{answer:?}")
        };
        assert_eq!(content.len(), 1);
        assert_eq!(content[0].get("type").and_then(Value::as_str), Some("text"));
        let text = content[0]
            .get("text")
            .and_then(Value::as_str)
            .unwrap()
            .to_string();
        (text, result.get("isError") == Some(&Value::Bool(true)))
    }

    /// The code of an error answer.
    fn code(answer: &Value) -> i64 {
        let error = answer.get("error").unwrap_or_else(|| panic!("{answer:?}"));
        match error.get("code") {
            Some(Value::Number(n)) => n.parse().unwrap(),
            _ => panic!("{answer:?}"),
        }
    }

    /// Closes the input, waits for the exit, and returns the standard error.
    fn finish(mut self) -> String {
        drop(self.stdin.take());
        let mut rest = String::new();
        self.stdout.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "", "output after the last answer");
        let status = self.child.wait().unwrap();
        assert!(status.success());
        let mut err = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        err
    }
}

const TOOLS: [&str; 13] = [
    "context",
    "defs",
    "refs",
    "callers",
    "callees",
    "outline",
    "symbols",
    "item_diff",
    "impact",
    "tests",
    "api",
    "history",
    "swarm",
];

#[test]
fn initialize_then_list_tools() {
    let repo = Repo::new();
    let mut s = repo.server();
    let init = s.initialize();
    let result = init.get("result").unwrap();
    assert_eq!(
        result.get("protocolVersion").and_then(Value::as_str),
        Some("2025-06-18")
    );
    assert!(
        result
            .get("capabilities")
            .and_then(|c| c.get("tools"))
            .is_some()
    );
    let info = result.get("serverInfo").unwrap();
    assert_eq!(
        info.get("name").and_then(Value::as_str),
        Some("nanoanalyzer")
    );
    let list = s.request("tools/list", "{}");
    let Some(Value::Array(tools)) = list.get("result").and_then(|r| r.get("tools")) else {
        panic!("{list:?}")
    };
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.get("name")?.as_str())
        .collect();
    assert_eq!(names, TOOLS);
    for t in tools {
        let schema = t.get("inputSchema").unwrap();
        assert_eq!(schema.get("type").and_then(Value::as_str), Some("object"));
        assert!(t.get("description").and_then(Value::as_str).is_some());
        let Some(Value::Array(required)) = schema.get("required") else {
            panic!("{t:?}")
        };
        for r in required {
            let name = r.as_str().unwrap();
            assert!(
                schema.get("properties").unwrap().get(name).is_some(),
                "{name}"
            );
        }
    }
    assert_eq!(
        s.request("ping", "{}").get("result"),
        Some(&Value::Object(Vec::new()))
    );
    s.finish();
}

#[test]
fn an_unknown_protocol_version_gets_the_newest() {
    let repo = Repo::new();
    let mut s = repo.server();
    let init = s.request(
        "initialize",
        r#"{"protocolVersion":"1999-01-01","capabilities":{}}"#,
    );
    let version = init.get("result").and_then(|r| r.get("protocolVersion"));
    assert_eq!(version.and_then(Value::as_str), Some("2025-06-18"));
    let mut s2 = repo.server();
    let init = s2.request("initialize", r#"{"protocolVersion":"2025-03-26"}"#);
    let version = init.get("result").and_then(|r| r.get("protocolVersion"));
    assert_eq!(version.and_then(Value::as_str), Some("2025-03-26"));
    s.finish();
    s2.finish();
}

#[test]
fn requests_before_initialize_are_refused() {
    let repo = Repo::new();
    let mut s = repo.server();
    assert_eq!(Server::code(&s.request("tools/list", "{}")), -32002);
    assert_eq!(
        Server::code(&s.request(
            "tools/call",
            r#"{"name":"callers","arguments":{"item":"run"}}"#
        )),
        -32002
    );
    assert!(s.request("ping", "{}").get("result").is_some());
    // initialize without a version is invalid, and the session stays uninitialized.
    assert_eq!(Server::code(&s.request("initialize", "{}")), -32602);
    assert_eq!(Server::code(&s.request("tools/list", "{}")), -32002);
    s.initialize();
    assert_eq!(
        Server::code(&s.request("initialize", r#"{"protocolVersion":"2025-06-18"}"#)),
        -32600
    );
    assert!(s.request("tools/list", "{}").get("result").is_some());
    s.finish();
}

/// Each tool gives the text of its command, from the same functions.
#[test]
fn every_tool_answers_as_its_command() {
    let repo = Repo::new();
    repo.git(&["branch", "side", "HEAD~1"]);
    let mut s = repo.server();
    s.initialize();
    let cases: &[(&str, &str, &[&str])] = &[
        ("defs", r#"{"name":"helper"}"#, &["defs", "HEAD", "helper"]),
        (
            "defs",
            r#"{"rev":"HEAD~1","name":"helper","at":"src/lib.rs:11"}"#,
            &["defs", "HEAD~1", "helper", "--at", "src/lib.rs:11"],
        ),
        ("refs", r#"{"name":"Shape"}"#, &["refs", "HEAD", "Shape"]),
        (
            "refs",
            r#"{"name":"helper","resolved":true}"#,
            &["refs", "HEAD", "helper", "--resolved"],
        ),
        (
            "callers",
            r#"{"item":"helper"}"#,
            &["callers", "HEAD", "helper"],
        ),
        ("callees", r#"{"item":"run"}"#, &["callees", "HEAD", "run"]),
        (
            "outline",
            r#"{"path":"src/lib.rs"}"#,
            &["outline", "HEAD", "src/lib.rs"],
        ),
        (
            "symbols",
            r#"{"query":"he","limit":1}"#,
            &["symbols", "HEAD", "he", "--limit", "1"],
        ),
        (
            "item_diff",
            r#"{"from":"HEAD~1","to":"HEAD"}"#,
            &["item-diff", "HEAD~1", "HEAD"],
        ),
        (
            "impact",
            r#"{"range":"HEAD~1..HEAD"}"#,
            &["impact", "HEAD~1..HEAD"],
        ),
        (
            "tests",
            r#"{"range":"HEAD~1..HEAD"}"#,
            &["tests", "HEAD~1..HEAD"],
        ),
        (
            "swarm",
            r#"{"base":"main","refs":["side"]}"#,
            &["swarm", "main", "side"],
        ),
        (
            "swarm",
            r#"{"base":"main","patterns":["refs/heads/s*"]}"#,
            &["swarm", "main", "--refs", "refs/heads/s*"],
        ),
        (
            "context",
            r#"{"target":"helper"}"#,
            &["context", "HEAD", "helper"],
        ),
        (
            "context",
            r#"{"target":"src/lib.rs:7","budget":120}"#,
            &["context", "HEAD", "src/lib.rs:7", "--budget", "120"],
        ),
        (
            "context",
            r#"{"target":"HEAD~1..HEAD"}"#,
            &["context", "HEAD~1..HEAD"],
        ),
        (
            "context",
            r#"{"target":"helper","part":"callers"}"#,
            &["context", "HEAD", "helper", "--part", "callers"],
        ),
        (
            "context",
            r#"{"target":"helper","part":"all","budget":8000}"#,
            &[
                "context", "HEAD", "helper", "--part", "all", "--budget", "8000",
            ],
        ),
        (
            "callers",
            r#"{"item":"helper","format":"json"}"#,
            &["--format", "json", "callers", "HEAD", "helper"],
        ),
        (
            "item_diff",
            r#"{"from":"HEAD~1","to":"HEAD","format":"json"}"#,
            &["--format", "json", "item-diff", "HEAD~1", "HEAD"],
        ),
        (
            "context",
            r#"{"target":"helper","format":"json"}"#,
            &["--format", "json", "context", "HEAD", "helper"],
        ),
        (
            "api",
            r#"{"range":"HEAD~1..HEAD"}"#,
            &["api", "HEAD~1..HEAD"],
        ),
        (
            "history",
            r#"{"target":"helper","format":"json"}"#,
            &["--format", "json", "history", "HEAD", "helper"],
        ),
        (
            "history",
            r#"{"target":"helper"}"#,
            &["history", "HEAD", "helper"],
        ),
    ];
    let mut seen = Vec::new();
    for (tool, args, cli) in cases {
        let (text, error) = s.call(tool, args);
        assert!(!error, "{tool} {args}: {text}");
        let want = repo.cli(cli);
        match parse(text.trim()) {
            // JSON `stats` count the work of the call, which memory saves.
            Ok(Value::Object(mut got)) => {
                let Ok(Value::Object(mut want)) = parse(want.trim()) else {
                    panic!("{want}")
                };
                got.retain(|m| m.0 != "stats");
                want.retain(|m| m.0 != "stats");
                assert_eq!(got, want, "{tool} {args}");
            }
            _ => assert_eq!(text, want, "{tool} {args}"),
        }
        assert!(!text.contains(MARKER), "{tool}: {text}");
        seen.push(*tool);
    }
    for tool in TOOLS {
        assert!(seen.contains(&tool), "{tool} not called");
    }
    s.finish();
}

#[test]
fn context_holds_what_an_edit_needs() {
    let repo = Repo::new();
    let text = repo.cli(&["context", "HEAD", "helper", "--part", "all"]);
    let has = |s: &str| assert!(text.contains(s), "{s:?} in\n{text}");
    // The source with its docs, from the start of its line.
    has(
        "## helper  src/lib.rs:6\n/// Doubles.\npub fn helper(s: &Shape) -> u32 {\n    s.w + s.w\n}\n",
    );
    has("## types\n  k::Shape  (struct, src/lib.rs:1)  `pub struct Shape`\n");
    has("## callers\n  k::run  (fn, src/lib.rs:10)  `pub fn run() -> u32`  calls at 11:5\n");
    // Farther callers, from the walk of `tests`.
    has("  k::outer  (fn, src/lib.rs:14)  -> k::run\n");
    has(
        "## tests\n  k lib tests::uses_outer  src/lib.rs:21\n      k::tests::uses_outer -> k::outer -> k::run -> k::helper\n",
    );
    // Both commits changed it, newest first.
    let history: Vec<&str> = text
        .lines()
        .skip_while(|l| *l != "## history")
        .skip(1)
        .take(2)
        .collect();
    assert!(history[0].ends_with("[body] helper: add"), "{history:?}");
    assert!(history[1].ends_with("[added] first"), "{history:?}");
    // A line inside the body names the same item; so does the range that changed it.
    let at_line = repo.cli(&["context", "HEAD", "src/lib.rs:7", "--part", "all"]);
    assert_eq!(at_line, text);
    let range = repo.cli(&["context", "HEAD~1..HEAD", "--part", "all"]);
    assert_eq!(
        range.lines().skip(1).collect::<Vec<_>>(),
        text.lines().skip(1).collect::<Vec<_>>()
    );
    assert!(range.starts_with("# context HEAD: 1 targets"), "{range}");
}

/// The history is the one that `git log -- <path>` gives: a merge brings in the commits of
/// its side branch, by committer time, and a merge equal to a parent is not listed. Dates are
/// in the committer's zone, and a subject joins the lines of the first paragraph.
#[test]
fn context_history_is_that_of_git_log() {
    let repo = Repo::new();
    let at = |date: &str, args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo.dir.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_COMMITTER_DATE", date)
            .env("GIT_AUTHOR_DATE", date)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let write = |text: &str| fs::write(repo.dir.path().join("src/lib.rs"), text).unwrap();
    let lib = LIB.replace("s.w * 2", "s.w + s.w");
    at(
        "2030-01-01T00:00:00+0000",
        &["checkout", "-q", "-b", "side"],
    );
    write(&lib.replace("s.w + s.w", "2 * s.w"));
    at(
        "2030-01-03T23:30:00-0300",
        &["commit", "-q", "-a", "-m", "side: one\nline two  \n\nbody"],
    );
    at("2030-01-01T00:00:00+0000", &["checkout", "-q", "main"]);
    fs::write(repo.dir.path().join("README"), "x").unwrap();
    at("2030-01-02T00:00:00+0000", &["add", "README"]);
    at(
        "2030-01-02T00:00:00+0000",
        &["commit", "-q", "-m", "main: readme"],
    );
    at(
        "2030-01-05T00:00:00+0000",
        &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
    );
    let text = repo.cli(&["context", "HEAD", "helper", "--part", "all"]);
    let history: Vec<&str> = text
        .lines()
        .skip_while(|l| *l != "## history")
        .skip(1)
        .take_while(|l| l.starts_with("  "))
        .collect();
    let log = repo.git(&["log", "--format=%h %cs", "--", "src/lib.rs"]);
    let log: Vec<&str> = log.lines().collect();
    assert_eq!(history.len(), 3, "{history:?}");
    assert!(
        history[0].ends_with("[body] side: one line two"),
        "{history:?}"
    );
    assert!(history[0].contains(" 2030-01-03 "), "{history:?}");
    assert!(history[1].ends_with("[body] helper: add"), "{history:?}");
    assert!(history[2].ends_with("[added] first"), "{history:?}");
    for (h, l) in history.iter().zip(&log) {
        let (id, date) = l.split_once(' ').unwrap();
        assert!(h.trim_start().starts_with(&id[..7]), "{h} {l}");
        assert!(h.contains(date), "{h} {l}");
    }
}

#[test]
fn context_lists_functions_named_as_values() {
    let repo = Repo::new();
    let lib = LIB.replace("s.w * 2", "s.w + s.w") + "\npub mod v;\n";
    let v = "pub fn via_value() -> Option<u32> {\n    Some(&crate::Shape { w: 1 }).map(crate::helper)\n}\n";
    repo.commit(&[("src/lib.rs", &lib), ("src/v.rs", v)], "v");
    // `map(helper)` may call `helper`: the function that names it depends on it.
    let text = repo.cli(&["context", "HEAD", "helper", "--part", "all"]);
    let caller = "  k::v::via_value  (fn, src/v.rs:1)  `pub fn via_value() -> Option<u32>`  \
                  names it as a value at 2:45\n";
    assert!(text.contains(caller), "{text}");
    assert!(!text.contains("## possible callers"), "{text}");
    let text = repo.cli(&["context", "HEAD", "via_value"]);
    let callee = "## callees\n  k::helper  (fn, src/lib.rs:6)  `pub fn helper(s: &Shape) -> u32`  as a value\n";
    assert!(text.contains(callee), "{text}");
}

#[test]
fn context_lists_the_calls_of_the_functions_declared_in_the_item() {
    let repo = Repo::new();
    let lib = format!(
        "{LIB}\npub fn deep() -> u32 {{\n    1\n}}\n\
         pub fn host() -> u32 {{\n    fn inner() -> u32 {{\n        crate::deep()\n    }}\n    inner()\n}}\n"
    );
    repo.commit(&[("src/lib.rs", &lib)], "nested");
    // `deep` is called in the body of `host`, inside the function that it declares.
    for target in ["host", "src/lib.rs:31"] {
        let text = repo.cli(&["context", "HEAD", target]);
        assert!(text.contains("## callees\n"), "{text}");
        assert!(text.contains("  k::deep  (fn, src/lib.rs:26)"), "{text}");
    }
}

#[test]
fn context_lists_what_a_call_with_no_exact_answer_may_call() {
    let repo = Repo::new();
    let lib = format!(
        "{LIB}\npub struct P;\nimpl P {{\n    pub fn poke(&self) -> u32 {{\n        1\n    }}\n}}\n\
         pub fn prod(v: &[P]) -> u32 {{\n    v.iter().map(|p| p.poke()).sum()\n}}\n"
    );
    repo.commit(&[("src/lib.rs", &lib)], "poke");
    // The closure's parameter has no known type: `poke` is the one method of that name.
    let text = repo.cli(&["context", "HEAD", "prod", "--part", "callees"]);
    let possible = "## possible callees\n  k::P::poke  (fn, src/lib.rs:28)  `pub fn poke(&self) -> u32`  .poke at 33:24\n";
    assert!(text.contains(possible), "{text}");
}

#[test]
fn context_ranks_a_possible_group_of_tests_with_the_certain_test_it_holds() {
    let repo = Repo::new();
    let lib = "pub fn a() {}\npub fn c1() { a() }\npub fn c2() { c1() }\npub fn c3() { c2() }\n\
               pub fn c4() { c3() }\npub fn c5() { c4() }\npub fn c6() { c5() }\npub fn c7() { c6() }\n\n\
               #[cfg(test)]\nmod tests {\n    #[test]\n    fn certain() {\n        super::a()\n    }\n\n\
                   #[some_attr]\n    fn possible(y: impl Sized) {\n        y.a();\n    }\n}\n";
    repo.commit(&[("src/lib.rs", lib)], "groups");
    // `tests::*` runs the certain test `tests::certain`: it goes before the farther callers.
    let text = repo.cli(&["context", "HEAD", "a", "--part", "all", "--budget", "200"]);
    let group = "## possible tests\n  k lib tests::*  src/lib.rs:18\n";
    assert!(text.contains(group), "{text}");
}

#[test]
fn context_cuts_whole_entries_to_the_budget() {
    let repo = Repo::new();
    let full = repo.cli(&[
        "--format", "json", "context", "HEAD", "helper", "--part", "all",
    ]);
    let full = parse(full.trim()).unwrap();
    let Some(Value::Array(all)) = full.get("entries") else {
        panic!()
    };
    let texts: Vec<&str> = all
        .iter()
        .map(|e| e.get("text").unwrap().as_str().unwrap())
        .collect();
    for budget in [60, 90, 130] {
        let text = repo.cli(&[
            "context",
            "HEAD",
            "helper",
            "--part",
            "all",
            "--budget",
            &budget.to_string(),
        ]);
        assert!(
            tokens(text.as_bytes()) <= budget,
            "{budget}: {}\n{text}",
            tokens(text.as_bytes())
        );
        assert!(text.contains("# left out: "), "{budget}: {text}");
        // Kept entries are whole: each is one of the full answer's entries, or the source's
        // signature alone.
        let json = repo.cli(&[
            "--format",
            "json",
            "context",
            "HEAD",
            "helper",
            "--part",
            "all",
            "--budget",
            &budget.to_string(),
        ]);
        let json = parse(json.trim()).unwrap();
        let Some(Value::Array(kept)) = json.get("entries") else {
            panic!()
        };
        for e in kept {
            let t = e.get("text").unwrap().as_str().unwrap();
            assert!(
                texts.contains(&t) || t == "pub fn helper(s: &Shape) -> u32",
                "{t}"
            );
        }
        let left = json
            .get("left_out")
            .unwrap()
            .get("entries")
            .unwrap()
            .as_u64()
            .unwrap();
        assert_eq!(kept.len() as u64 + left, all.len() as u64);
    }
    // Ranked: what the budget keeps first is the source, then the certain near entries.
    let small = repo.cli(&[
        "context", "HEAD", "helper", "--part", "all", "--budget", "90",
    ]);
    assert!(small.contains("## helper"), "{small}");
    assert!(!small.contains("## history"), "{small}");
}

#[test]
fn tool_errors_and_invalid_params() {
    let repo = Repo::new();
    let mut s = repo.server();
    s.initialize();
    let invalid = [
        r#"{"name":"nope","arguments":{}}"#,
        r#"{"name":"callers","arguments":{}}"#,
        r#"{"name":"callers","arguments":{"item":7}}"#,
        r#"{"name":"callers","arguments":{"item":"run","extra":1}}"#,
        r#"{"name":"callers","arguments":{"item":"run","budget":-1}}"#,
        r#"{"name":"callers","arguments":{"item":"run","format":"xml"}}"#,
        r#"{"name":"callers","arguments":"run"}"#,
        r#"{"name":"swarm","arguments":{"base":"main"}}"#,
        r#"{"name":"outline","arguments":{"path":"src/lib.rs","format":"json"}}"#,
        r#"{"name":"callers","arguments":{"item":"run","format":"json","budget":10}}"#,
        r#"{"arguments":{}}"#,
    ];
    for params in invalid {
        assert_eq!(
            Server::code(&s.request("tools/call", params)),
            -32602,
            "{params}"
        );
    }
    // A command that fails is a tool error, with the command line's message.
    for (tool, args, message) in [
        (
            "callers",
            r#"{"item":"absent"}"#,
            "nanoanalyzer: no item `absent` at HEAD",
        ),
        (
            "context",
            r#"{"target":"absent"}"#,
            "nanoanalyzer: no item `absent` at HEAD",
        ),
        (
            "outline",
            r#"{"path":"src/none.rs"}"#,
            "nanoanalyzer: no .rs file `src/none.rs` at HEAD",
        ),
        (
            "defs",
            r#"{"rev":"no-such-rev","name":"x"}"#,
            "nanoanalyzer: unknown revision `no-such-rev`",
        ),
        (
            "defs",
            r#"{"rev":"--output=/tmp/x","name":"x"}"#,
            "nanoanalyzer: unknown revision `--output=/tmp/x`",
        ),
    ] {
        let (text, error) = s.call(tool, args);
        assert!(error, "{tool}: {text}");
        assert_eq!(text, message);
    }
    assert_eq!(Server::code(&s.request("tools/nope", "{}")), -32601);
    // The server still answers.
    let (text, error) = s.call("callers", r#"{"item":"helper"}"#);
    assert!(!error && text.contains("k::run"), "{text}");
    s.finish();
}

#[test]
fn malformed_input_gets_errors_and_the_server_goes_on() {
    let repo = Repo::new();
    let mut s = repo.server();
    s.initialize();
    let null_id = |v: &Value| assert_eq!(v.get("id"), Some(&Value::Null), "{v:?}");
    for (line, code) in [
        (&b"garbage"[..], -32700),
        (b"{\"jsonrpc\":\"2.0\",\"id\":1,", -32700),
        (b"\xff\xfe{}", -32700),
        (
            b"[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}]",
            -32600,
        ),
        (
            b"{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ping\"}",
            -32600,
        ),
        (
            b"{\"jsonrpc\":\"2.0\",\"id\":true,\"method\":\"ping\"}",
            -32600,
        ),
        (b"\"just a string\"", -32600),
    ] {
        s.send(line);
        let answer = s.read();
        assert_eq!(
            Server::code(&answer),
            code,
            "{}",
            String::from_utf8_lossy(line)
        );
        null_id(&answer);
    }
    // A wrong version keeps its id.
    let answer = s.ask(r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#);
    assert_eq!(
        (Server::code(&answer), answer.get("id")),
        (-32600, Some(&Value::Number("1".into())))
    );
    let deep = "[".repeat(10_000);
    s.send(deep.as_bytes());
    assert_eq!(Server::code(&s.read()), -32700);
    // An id that is kept, with a wrong request.
    let answer = s.ask(r#"{"jsonrpc":"2.0","id":"x","method":"ping","params":"p"}"#);
    assert_eq!(Server::code(&answer), -32600);
    assert_eq!(answer.get("id").and_then(Value::as_str), Some("x"));
    let answer = s.ask(r#"{"jsonrpc":"2.0","id":5}"#);
    assert_eq!(Server::code(&answer), -32600);
    // Notifications, responses and empty lines get no answer: the next answer is the ping's.
    s.send(br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#);
    s.send(br#"{"jsonrpc":"2.0","method":"no/such/notification"}"#);
    s.send(br#"{"jsonrpc":"2.0","id":9,"result":{}}"#);
    s.send(b"");
    s.send(b"   \r");
    let answer = s.ask(r#"{"jsonrpc":"2.0","id":"after","method":"ping"}"#);
    assert_eq!(answer.get("id").and_then(Value::as_str), Some("after"));
    // Ids come back as written.
    let answer = s.ask(r#"{"jsonrpc":"2.0","id":-1.5e3,"method":"ping"}"#);
    assert_eq!(answer.get("id"), Some(&Value::Number("-1.5e3".into())));
    s.finish();
}

#[test]
fn a_message_over_the_limit_is_refused_and_skipped() {
    let repo = Repo::new();
    let mut s = repo.server();
    s.initialize();
    let big = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"params\":{{\"x\":\"{}\"}}}}",
        "a".repeat(17 << 20)
    );
    s.send(big.as_bytes());
    let answer = s.read();
    assert_eq!(Server::code(&answer), -32700);
    assert!(s.request("ping", "{}").get("result").is_some());
    s.finish();
}

#[test]
fn large_outputs_are_cut_to_the_budget() {
    let repo = Repo::new();
    let many: String = (0..600)
        .map(|i| format!("pub fn function_number_{i}() {{}}\n"))
        .collect();
    repo.commit(
        &[
            ("src/many.rs", &many),
            ("src/lib.rs", &format!("pub mod many;\n{LIB}")),
        ],
        "many",
    );
    let full = repo.cli(&["outline", "HEAD", "src/many.rs"]);
    assert!(tokens(full.as_bytes()) > 8000 / 2);
    let mut s = repo.server();
    s.initialize();
    for budget in [1, 30, 500, 4000] {
        let (text, error) = s.call(
            "outline",
            &format!(r#"{{"path":"src/many.rs","budget":{budget}}}"#),
        );
        assert!(!error);
        let last = text.lines().last().unwrap();
        assert!(last.starts_with(MARKER), "{last}");
        assert!(
            tokens(text.as_bytes()) <= budget.max(tokens(last.as_bytes()) + 1),
            "{budget}"
        );
        let kept = text.lines().count() - 1;
        assert!(
            full.starts_with(
                &text
                    .lines()
                    .take(kept)
                    .map(|l| format!("{l}\n"))
                    .collect::<String>()
            )
        );
        assert!(
            last.contains(&format!("cut {} of 600 lines", 600 - kept)),
            "{last}"
        );
        // The command line cuts the same way.
        assert_eq!(
            text,
            repo.cli(&[
                "--budget",
                &budget.to_string(),
                "outline",
                "HEAD",
                "src/many.rs"
            ])
        );
    }
    // The default budget is 8000 tokens; this output is under it, so it comes whole.
    let (text, _) = s.call("outline", r#"{"path":"src/many.rs"}"#);
    assert_eq!(text, full);
    let (text, _) = s.call("outline", r#"{"path":"src/many.rs","budget":100000}"#);
    assert_eq!(text, full);
    s.finish();
}

/// The second call of a query reads no record from disk and loads no revision; after a
/// commit that edits one file, the next revision parses that file only.
#[test]
fn warm_calls_reuse_records_and_revisions() {
    let repo = Repo::new();
    let lib = LIB.replace("s.w * 2", "s.w + s.w") + "\npub mod b;\n";
    let b = "pub fn b() -> u32 {\n    crate::helper(&crate::Shape { w: 1 })\n}\n";
    repo.commit(&[("src/lib.rs", &lib), ("src/b.rs", b)], "b");
    let mut s = Server::start({
        let mut c = repo.command();
        c.env("NANOANALYZER_COUNTERS", "1");
        c
    });
    s.initialize();
    for _ in 0..2 {
        assert!(!s.call("callers", r#"{"item":"helper"}"#).1);
    }
    repo.commit(
        &[("src/lib.rs", &lib.replace("s.w + s.w", "s.w * 3"))],
        "edit",
    );
    assert!(!s.call("callers", r#"{"item":"helper"}"#).1);
    assert!(!s.call("callers", r#"{"rev":"HEAD~1","item":"helper"}"#).1);
    for _ in 0..2 {
        assert!(!s.call("context", r#"{"target":"helper"}"#).1);
    }
    let err = s.finish();
    let lines: Vec<&str> = err
        .lines()
        .filter(|l| l.starts_with("counters: "))
        .collect();
    let calls: Vec<(&str, &str)> = lines.chunks(2).map(|c| (c[0], c[1])).collect();
    assert_eq!(calls.len(), 6, "{err}");
    // Cold: the facts are parsed and written.
    assert!(calls[0].0.contains("misses 2, writes 2"), "{}", calls[0].0);
    assert!(
        calls[0].1.contains("revisions loaded 1, reused 0"),
        "{}",
        calls[0].1
    );
    // Warm: nothing read, the revision reused.
    assert!(
        calls[1]
            .0
            .starts_with("counters: store reads 0 (0 bytes), misses 0, writes 0"),
        "{}",
        calls[1].0
    );
    assert!(
        calls[1].1.contains("revisions loaded 1, reused 1"),
        "{}",
        calls[1].1
    );
    // A new revision: one file is new, the others' records come from memory.
    assert!(
        calls[2]
            .0
            .starts_with("counters: store reads 0 (0 bytes), misses 1, writes 1"),
        "{}",
        calls[2].0
    );
    assert!(
        calls[2].1.starts_with("counters: cache hits 1 "),
        "{}",
        calls[2].1
    );
    assert!(
        calls[2].1.contains("revisions loaded 2, reused 1"),
        "{}",
        calls[2].1
    );
    // The old revision is still held.
    assert!(
        calls[3]
            .0
            .starts_with("counters: store reads 0 (0 bytes), misses 0, writes 0"),
        "{}",
        calls[3].0
    );
    assert!(
        calls[3].1.contains("revisions loaded 2, reused 2"),
        "{}",
        calls[3].1
    );
    // The second context reads no record from disk either, and its walk builds the uses of
    // no name again: the side kept them.
    assert!(
        calls[5]
            .0
            .starts_with("counters: store reads 0 (0 bytes), misses 0, writes 0"),
        "{}",
        calls[5].0
    );
    let names = |line: &str| -> u64 {
        let n = line.split("walks built the uses of ").nth(1).expect(line);
        n.split(" names").next().expect(line).parse().expect(line)
    };
    assert!(names(calls[4].1) > 0, "{}", calls[4].1);
    assert_eq!(names(calls[5].1), names(calls[4].1), "{}", calls[5].1);
}

#[test]
fn stdout_holds_only_answers() {
    let repo = Repo::new();
    let out = repo
        .command()
        .arg("mcp")
        .stdin({
            let path = repo.store.path().join("input.jsonl");
            fs::write(
                &path,
                "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\"}}\n\
                 {\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\
                 {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"defs\",\"arguments\":{\"name\":\"helper\",\"from\":\"src/none.rs\"}}}\n",
            )
            .unwrap();
            fs::File::open(path).unwrap()
        })
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 2, "{text}");
    for line in text.lines() {
        parse(line).unwrap();
    }
    // The warning of `defs --from` goes to stderr, as on the command line.
    assert!(String::from_utf8_lossy(&out.stderr).contains("warning: no .rs file `src/none.rs`"));
}

#[test]
fn the_macros_argument_expands_per_call_and_keeps_its_world_apart() {
    let repo = Repo::new();
    repo.commit(
        &[(
            "src/made.rs",
            "macro_rules! mk { () => { pub fn made() {} }; }\nmk!();\npub fn calls_made() { made(); }\n",
        )],
        "made",
    );
    repo.commit(&[("src/lib.rs", &format!("{LIB}pub mod made;\n"))], "mod");
    let mut s = repo.server();
    s.initialize();
    let off = s.call("callees", r#"{"item":"calls_made"}"#);
    let on = s.call("callees", r#"{"item":"calls_made","macros":true}"#);
    assert!(!off.1 && !on.1, "{off:?} {on:?}");
    assert!(on.0.contains("item written by a macro"), "{}", on.0);
    assert!(!off.0.contains("item written by a macro"), "{}", off.0);
    // The same revision again, each way: the world held for one is not the other's.
    assert_eq!(
        s.call("callees", r#"{"item":"calls_made","macros":false}"#),
        off
    );
    assert_eq!(
        s.call("callees", r#"{"item":"calls_made","macros":true}"#),
        on
    );
    s.finish();
}

/// The first answer is small: the target's signature, its direct callers and callees as
/// signatures, the names of the tests that reach it, and a line that says what is left and
/// how to ask for it.
#[test]
fn context_brief_by_default() {
    let repo = Repo::new();
    let text = repo.cli(&["context", "HEAD", "helper"]);
    let has = |s: &str| assert!(text.contains(s), "{s:?} in\n{text}");
    let lacks = |s: &str| assert!(!text.contains(s), "{s:?} in\n{text}");
    has("## helper  src/lib.rs:6\npub fn helper(s: &Shape) -> u32\n");
    lacks("s.w + s.w");
    has("## callers\n  k::run  (fn, src/lib.rs:10)  `pub fn run() -> u32`  calls at 11:5\n");
    has("## tests\n  k lib tests::uses_outer  src/lib.rs:21\n");
    // No chains, farther callers, types or history in the first answer.
    lacks("k::tests::uses_outer -> k::outer");
    lacks("-> k::run");
    lacks("## types");
    lacks("## history");
    let last = text.lines().last().unwrap();
    assert!(last.starts_with("# more: "), "{text}");
    for part in ["source 1", "callers 1", "callees 1", "history 2"] {
        assert!(last.contains(part), "{part:?} in {last}");
    }
    assert!(last.contains("part"), "{last}");
    assert!(tokens(text.as_bytes()) <= 800, "{text}");
    // The same from a line in the body.
    assert_eq!(repo.cli(&["context", "HEAD", "src/lib.rs:7"]), text);
}

/// Many callers: the first answer lists a few, and counts the rest.
#[test]
fn context_brief_stays_small() {
    let repo = Repo::new();
    let mut lib = LIB.replace("s.w * 2", "s.w + s.w");
    for i in 0..30 {
        lib += &format!("\npub fn caller_{i}() -> u32 {{\n    helper(&Shape {{ w: {i} }})\n}}\n");
    }
    repo.commit(&[("src/lib.rs", &lib)], "callers");
    let text = repo.cli(&["context", "HEAD", "helper"]);
    let listed = text.lines().filter(|l| l.contains("calls at")).count();
    assert!((1..=6).contains(&listed), "{listed}: {text}");
    let last = text.lines().last().unwrap();
    assert!(last.contains(&format!("callers {}", 32 - listed)), "{last}");
    // The callers part lists every one.
    let callers = repo.cli(&["context", "HEAD", "helper", "--part", "callers"]);
    assert_eq!(
        callers.lines().filter(|l| l.contains("calls at")).count(),
        31
    );
}

/// `--part` (MCP `part`) gives one part in full: the source, callers, callees, tests or
/// history; `all` is every part, ranked and cut to the budget.
#[test]
fn context_part_expands_one_part() {
    let repo = Repo::new();
    let part = |p: &str| repo.cli(&["context", "HEAD", "helper", "--part", p]);
    let source = part("source");
    assert!(
        source.contains("## helper  src/lib.rs:6\n/// Doubles.\npub fn helper(s: &Shape) -> u32 {\n    s.w + s.w\n}\n"),
        "{source}"
    );
    assert!(!source.contains("## callers"), "{source}");
    let callers = part("callers");
    assert!(
        callers.contains("## callers\n  k::run  (fn, src/lib.rs:10)"),
        "{callers}"
    );
    assert!(
        callers.contains("  k::outer  (fn, src/lib.rs:14)  -> k::run\n"),
        "{callers}"
    );
    assert!(!callers.contains("s.w + s.w"), "{callers}");
    let callees = part("callees");
    assert!(
        callees.contains("## types\n  k::Shape  (struct, src/lib.rs:1)"),
        "{callees}"
    );
    let tests = part("tests");
    assert!(
        tests.contains("      k::tests::uses_outer -> k::outer -> k::run -> k::helper\n"),
        "{tests}"
    );
    let history = part("history");
    assert!(history.contains("[body] helper: add"), "{history}");
    assert!(!history.contains("## tests"), "{history}");
    let all = part("all");
    for s in [&source, &callers, &tests, &history] {
        for line in s.lines().filter(|l| l.starts_with("  ")) {
            assert!(all.contains(line), "{line:?} in\n{all}");
        }
    }
    let out = repo
        .command()
        .args(["context", "HEAD", "helper", "--part", "bodies"])
        .output()
        .unwrap();
    assert!(!out.status.success());
}
