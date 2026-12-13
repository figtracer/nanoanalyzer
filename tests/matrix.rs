//! The input contract of `docs/design.md` ("Inputs and limits"), checked cell by cell. Each
//! input class runs under each environment: no limit, `ulimit -v` of 128 MB to 2 GB (Linux
//! only: macOS does not enforce it) and a small `ulimit -s`. A cell passes if the command gives
//! the correct output, or stops with one error line and exit status 1, as the contract states
//! for that cell. A signal, a panic, other text on stderr, a wrong output or a run past the
//! deadline fails it.
//!
//! The deep and large inputs take time, so the test is ignored by default. Run it with
//! `cargo test --release --locked --test matrix -- --ignored --nocapture`. `MATRIX_BIN` runs
//! it against another build of the CLI, such as an older commit; `MATRIX_ENVS` keeps only the
//! environments whose label contains one of its comma-separated words, and `MATRIX_DEADLINE`
//! sets the deadline in seconds.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use tempfile::TempDir;

/// How long one command may take, unless `MATRIX_DEADLINE` says otherwise. The slowest cell, a
/// 32 MB file, takes about 5 s in a release build.
fn deadline() -> Duration {
    let secs = std::env::var("MATRIX_DEADLINE").map_or(60, |s| s.parse().unwrap());
    Duration::from_secs(secs)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Env {
    None,
    /// `ulimit -v`, in KB.
    Vmem(u32),
    /// `ulimit -s`, in KB.
    Stack(u32),
}

impl Env {
    fn label(self) -> String {
        match self {
            Env::None => "none".into(),
            Env::Vmem(kb) => format!("-v {}M", kb / 1024),
            Env::Stack(kb) => format!("-s {kb}K"),
        }
    }

    fn shell(self) -> String {
        match self {
            Env::None => String::new(),
            Env::Vmem(kb) => format!("ulimit -v {kb} && "),
            Env::Stack(kb) => format!("ulimit -s {kb} && "),
        }
    }
}

fn envs() -> Vec<Env> {
    let mut envs = vec![Env::None];
    if cfg!(target_os = "linux") {
        envs.extend([128, 256, 512, 1024, 2048].map(|mb| Env::Vmem(mb * 1024)));
    }
    envs.push(Env::Stack(256));
    if let Ok(keep) = std::env::var("MATRIX_ENVS") {
        envs.retain(|e| keep.split(',').any(|w| e.label().contains(w)));
    }
    envs
}

/// What a cell must give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Want {
    /// The correct output.
    Ok,
    /// One error line and exit status 1.
    Err,
    /// The correct output if the memory suffices, else one error line and exit status 1.
    OkOrErr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    Ok,
    /// One error line, kept for the log.
    Err(String),
    /// Anything else, with a short reason.
    Fail(String),
}

struct Input {
    name: String,
    text: String,
    /// The number of items `item-diff` reports as added.
    added: usize,
    /// What the cell must give under no limit and under `ulimit -s`.
    want: Want,
    /// What the cell must give under `ulimit -v`.
    want_vmem: Want,
    /// How many nested directories the file is in, if not in `src/` (see [`path`]).
    dirs: usize,
}

fn input(name: &str, text: String, added: usize, want: Want) -> Input {
    // Memory: correct output must not depend on the limit, except for the large files.
    Input {
        name: name.into(),
        text,
        added,
        want,
        want_vmem: want,
        dirs: 0,
    }
}

/// A shape of nesting, and the text of a file that nests it to a given depth.
type Shape = (&'static str, fn(usize) -> String);

/// The deep inputs: each shape at 1k, 10k, 100k and 1M levels.
fn deep_inputs() -> Vec<Input> {
    let shapes: [Shape; 5] = [
        ("parens", |n| {
            format!(
                "pub fn f() -> u8 {{ {}1{} }}\n",
                "(".repeat(n),
                ")".repeat(n)
            )
        }),
        ("blocks", |n| {
            format!("pub fn f() {{ {}{} }}\n", "{ ".repeat(n), "} ".repeat(n))
        }),
        ("mods", |n| {
            format!("{}{}\n", "mod a { ".repeat(n), "} ".repeat(n))
        }),
        ("paths", |n| {
            format!("pub fn f() {{ a{}; }}\n", "::a".repeat(n))
        }),
        ("else-if", |n| {
            format!("pub fn f() {{ if a {{}} {}}}\n", "else if a {} ".repeat(n))
        }),
    ];
    let mut out = Vec::new();
    for (name, make) in shapes {
        for n in [1_000, 10_000, 100_000, 1_000_000] {
            let added = if name == "mods" { n } else { 1 };
            let want = if n <= 1_000 { Want::Ok } else { Want::Err };
            out.push(input(&format!("{name} {}", size(n)), make(n), added, want));
        }
    }
    out
}

/// More shapes of nesting, at 1k and 1M levels: chains that no bracket delimits, a `match`
/// whose scrutinee hides an `or` chain from a naive reading of the arms, code that the parser
/// reads after an error, and many `<` groups open at once.
fn other_deep_inputs() -> Vec<Input> {
    let shapes: [Shape; 12] = [
        ("prefix `!`", |n| {
            format!("pub fn f() {{ {}x; }}\n", "!".repeat(n))
        }),
        ("binary `+`", |n| {
            format!("pub fn f() {{ 1{}; }}\n", " + 1".repeat(n))
        }),
        ("method calls", |n| {
            format!("pub fn f() {{ a{}; }}\n", ".b()".repeat(n))
        }),
        ("closures", |n| {
            format!("pub fn f() {{ {}x; }}\n", "|a, b| ".repeat(n))
        }),
        ("generic arguments", |n| {
            format!("pub type T = {}u8{};\n", "A<B, ".repeat(n), ">".repeat(n))
        }),
        ("`|` after `if match`", |n| {
            format!(
                "pub fn f() {{ if match x {{ _ => true }} {{ a{} }} }}\n",
                " | a".repeat(n)
            )
        }),
        ("`|` in a guard", |n| {
            format!(
                "pub fn f() {{ match x {{ A if a{} => {{}} _ => {{}} }} }}\n",
                " | a".repeat(n)
            )
        }),
        ("token tree after a field", |n| {
            format!("pub fn f() {{ x.y !({}x) }}\n", "!".repeat(n))
        }),
        ("`#!`", |n| {
            format!("pub fn f() {{ if {}x {{}} }}\n", "#! ".repeat(n))
        }),
        ("`;` after `!`", |n| {
            format!("pub fn f() {{ {}x }}\n", "! ; % ".repeat(n))
        }),
        ("closure binders", |n| {
            format!(
                "pub fn f() {{ let _ = {}x; }}\n",
                "for<'a> |a, b| ".repeat(n)
            )
        }),
        ("open `<` groups", |n| {
            format!("pub type T = {}{};\n", "a<".repeat(n), "(b)".repeat(n))
        }),
    ];
    let mut out = Vec::new();
    for (name, make) in shapes {
        for n in [1_000, 1_000_000] {
            // A closure with two parameters is five tokens a level, so 1000 of them nest over
            // the limit.
            let want = if n <= 1_000 && !name.starts_with("closure") {
                Want::Ok
            } else {
                Want::Err
            };
            out.push(input(&format!("{name} {}", size(n)), make(n), 1, want));
        }
    }
    // An or-pattern is flat, so a long one is no deeper than a short one.
    let mut or = input(
        "or-pattern of 100k alternatives",
        format!(
            "pub fn f() {{ match x {{ 0{} => {{}} _ => {{}} }} }}\n",
            (1..100_000).map(|i| format!(" | {i}")).collect::<String>()
        ),
        1,
        Want::Ok,
    );
    or.want_vmem = Want::OkOrErr;
    out.push(or);
    out
}

fn size(n: usize) -> String {
    match n {
        n if n >= 1_000_000 => format!("{}M", n / 1_000_000),
        n => format!("{}k", n / 1_000),
    }
}

fn macro_inputs() -> Vec<Input> {
    let n = 1_000_000;
    let flat: String = "a ".repeat(n);
    let commas: String = "a, ".repeat(n);
    let mut out = vec![
        input(
            "macro call, 1M tokens",
            format!("pub fn f() {{}}\nm! {{ {flat}}}\n"),
            2,
            Want::Ok,
        ),
        input(
            "macro call, 1M arguments",
            format!("pub fn f() {{}}\nm!({commas});\n"),
            2,
            Want::Ok,
        ),
        // A local macro: the call is over the step budget, so it does not expand.
        input(
            "local macro call, 1M tokens",
            format!("macro_rules! m {{ ($($t:tt)*) => {{ $($t)* }}; }}\nm! {{ {flat}}}\n"),
            2,
            Want::Ok,
        ),
        // A local macro whose expansion is 1000 blocks deep: it expands.
        input(
            "local macro, expansion 1k deep",
            format!(
                "macro_rules! m {{ ($($t:tt)*) => {{ pub fn g() {{ $($t)* }} }}; }}\nm!({}{});\n",
                "{ ".repeat(1_000),
                "} ".repeat(1_000)
            ),
            3,
            Want::Ok,
        ),
        // A local macro call that uses most of the matcher's step budget, and expands.
        input(
            "local macro call, 1500 items",
            format!(
                "macro_rules! m {{ ($($t:tt)*) => {{ $($t)* }}; }}\nm! {{ {}}}\n",
                (0..1500)
                    .map(|i| format!("fn a{i}() {{}} "))
                    .collect::<String>()
            ),
            1 + 1500 + 1,
            Want::Ok,
        ),
    ];
    // A call of 1M tokens is a file of 2 to 3 MB that takes about 170 MB of memory, so a low
    // memory limit may refuse it, as it may a large file.
    for i in &mut out[..3] {
        i.want_vmem = Want::OkOrErr;
    }
    for n in [1_000, 10_000, 100_000, 1_000_000] {
        let want = if n <= 1_000 { Want::Ok } else { Want::Err };
        out.push(input(
            &format!("macro call nested {}", size(n)),
            format!(
                "pub fn f() {{}}\nm!({}a{});\n",
                "(".repeat(n),
                ")".repeat(n)
            ),
            2,
            want,
        ));
    }
    out
}

/// A small file under directories that nest to git's limit, 2048 levels, and far over it.
fn nested_dir_inputs() -> Vec<Input> {
    [(2_048, Want::Ok), (20_000, Want::Err)]
        .into_iter()
        .map(|(dirs, want)| Input {
            dirs,
            ..input(
                &format!("directories {dirs} deep"),
                "pub fn f() {}\n".into(),
                1,
                want,
            )
        })
        .collect()
}

fn normal_inputs() -> Vec<Input> {
    // About 0.7 MB of ordinary code: structs, impls with methods, traits, enums, a local macro
    // and its calls, nested modules and expressions.
    let mut text = String::from(
        "//! Normal code.\nuse std::collections::BTreeMap;\n\
         macro_rules! getter { ($n:ident) => { pub fn $n(&self) -> u64 { self.a } }; }\n",
    );
    let mut added = 1 + 1;
    for i in 0..1000 {
        let _ = write!(
            text,
            "/// Doc {i}.\n#[derive(Debug, Clone)]\npub struct S{i} {{ pub a: u64, b: Vec<Option<u8>> }}\n\
             impl S{i} {{\n    pub fn new(a: u64) -> Self {{ Self {{ a, b: vec![None; 4] }} }}\n    \
             getter!(get{i});\n    pub fn sum(&self, m: &BTreeMap<u64, u64>) -> u64 {{\n        \
             let mut t = 0;\n        for (k, v) in m.iter().filter(|(k, _)| **k > self.a) {{\n            \
             if let Some(x) = self.b.get(*k as usize).copied().flatten() {{ t += u64::from(x) * v; }} \
             else if *k % 2 == 0 {{ t += k; }} else {{ t = t.wrapping_mul(3) + (k >> 1); }}\n        \
             }}\n        match t {{ 0 => 1, 1..=9 => t * 2, _ => t }}\n    }}\n}}\n\
             pub trait T{i} {{ fn run(&self) -> Result<(), String>; }}\n\
             pub enum E{i} {{ A, B(u8), C {{ x: i32 }} }}\n\
             pub mod m{i} {{ pub mod inner {{ pub const K: [u8; 4] = [1, 2, 3, 4]; }} }}\n"
        );
        // struct, impl, new, generated getter, sum, trait, run, enum, two mods, const.
        added += 11;
    }
    vec![input("normal code, 0.7 MB", text, added, Want::Ok)]
}

fn large_inputs() -> Vec<Input> {
    let body: String = (0..40)
        .map(|j| format!("    let a{j} = x.wrapping_mul({j}) ^ (x >> {});\n", j % 7))
        .collect();
    let fns = 32 * 1024 * 1024 / (body.len() + 40);
    let mut text = String::with_capacity(32 << 20);
    for i in 0..fns {
        let _ = write!(text, "pub fn f{i}(x: u64) -> u64 {{\n{body}    x\n}}\n");
    }
    let mut table = String::from("pub const T: &[u32] = &[\n");
    while table.len() < 32 << 20 {
        table.push_str("    1, 22, 333, 4444, 55555, 666666, 7777777, 88888888,\n");
    }
    table.push_str("];\n");
    let mut large = vec![
        input("large file, 32 MB of functions", text, fns, Want::Ok),
        input("large file, 32 MB table", table, 1, Want::Ok),
    ];
    for i in &mut large {
        i.want_vmem = Want::OkOrErr;
    }
    large
}

/// The path of the file of an input: `src/x.rs`, or `x.rs` under `dirs` nested directories.
fn path(dirs: usize) -> String {
    match dirs {
        0 => "src/x.rs".into(),
        _ => format!("{}x.rs", "d/".repeat(dirs)),
    }
}

/// A repository with an empty first commit and the file of an input in the second. A file
/// under nested directories is written with `git fast-import`, since a work tree that deep
/// may not fit the paths of the file system.
fn repo(text: &str, dirs: usize) -> TempDir {
    if dirs > 0 {
        use std::io::Write as _;
        let dir = TempDir::new().unwrap();
        let init = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["init", "-q", "-b", "main"])
            .status()
            .unwrap();
        assert!(init.success());
        let head = "commit refs/heads/main\ncommitter t <t@t> 0 +0000\ndata 1\nc\n";
        let stream = format!(
            "{head}\n{head}M 100644 inline {}\ndata {}\n{text}\n",
            path(dirs),
            text.len()
        );
        let mut child = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["fast-import", "--quiet"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(stream.as_bytes()).unwrap();
        drop(stdin);
        assert!(child.wait().unwrap().success());
        return dir;
    }
    let dir = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "empty"]);
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/x.rs"), text).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "x"]);
    dir
}

fn bin() -> PathBuf {
    std::env::var_os("MATRIX_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_nanoanalyzer")))
}

/// Runs `item-diff HEAD~1 HEAD` with a fresh store under `env`, and classifies the result.
fn run(repo: &Path, env: Env, added: usize, dirs: usize) -> Outcome {
    let store = TempDir::new().unwrap();
    let out_file = store.path().join("out");
    let err_file = store.path().join("err");
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(format!("{}exec \"$@\"", env.shell()))
        .arg("sh")
        .arg(bin())
        .arg("-C")
        .arg(repo)
        .args(["item-diff", "HEAD~1", "HEAD"])
        .env("NANOANALYZER_STORE", store.path().join("store"))
        .stdin(Stdio::null())
        .stdout(fs::File::create(&out_file).unwrap())
        .stderr(fs::File::create(&err_file).unwrap())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if start.elapsed() > deadline() {
            let _ = child.kill();
            let _ = child.wait();
            return Outcome::Fail(format!("no exit within {} s", deadline().as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = fs::read(&out_file).unwrap();
    let stderr = String::from_utf8_lossy(&fs::read(&err_file).unwrap()).into_owned();
    let first_err = stderr.lines().next().unwrap_or("").to_string();
    let Some(code) = status.code() else {
        use std::os::unix::process::ExitStatusExt;
        return Outcome::Fail(format!(
            "signal {}: {}",
            status.signal().unwrap_or(0),
            trim(&first_err)
        ));
    };
    if stderr.contains("panicked") {
        return Outcome::Fail(format!("panic: {}", trim(&first_err)));
    }
    if code == 0 {
        let summary =
            format!("# 1 files: {added} added, 0 removed, 0 changed items\n").into_bytes();
        if !stderr.is_empty() {
            return Outcome::Fail(format!("exit 0 with stderr: {}", trim(&first_err)));
        }
        let head = format!("{} (added)\n", path(dirs)).into_bytes();
        if !stdout.starts_with(&head) || !stdout.ends_with(&summary) {
            let tail =
                String::from_utf8_lossy(&stdout[stdout.len().saturating_sub(80)..]).into_owned();
            return Outcome::Fail(format!("wrong output: {}", trim(&tail)));
        }
        return Outcome::Ok;
    }
    if code == 1 && stderr.lines().count() == 1 && stderr.starts_with("nanoanalyzer: ") {
        return Outcome::Err(trim(&first_err));
    }
    Outcome::Fail(format!(
        "exit {code}, {} stderr lines: {}",
        stderr.lines().count(),
        trim(&first_err)
    ))
}

fn trim(s: &str) -> String {
    let s = s.trim().replace('\n', " | ");
    match s.char_indices().nth(100) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s,
    }
}

fn allowed(want: Want, got: &Outcome) -> bool {
    matches!(
        (want, got),
        (Want::Ok, Outcome::Ok)
            | (Want::Err, Outcome::Err(_))
            | (Want::OkOrErr, Outcome::Ok | Outcome::Err(_))
    )
}

#[test]
#[ignore = "slow: run with --release -- --ignored"]
fn input_contract_matrix() {
    let envs = envs();
    let mut inputs = normal_inputs();
    inputs.extend(deep_inputs());
    inputs.extend(other_deep_inputs());
    inputs.extend(macro_inputs());
    inputs.extend(large_inputs());
    inputs.extend(nested_dir_inputs());
    let mut table = String::from("| Input |");
    for e in &envs {
        let _ = write!(table, " {} |", e.label());
    }
    table.push_str("\n| --- |");
    for _ in &envs {
        table.push_str(" --- |");
    }
    table.push('\n');
    let mut failed = Vec::new();
    for i in &inputs {
        let dir = repo(&i.text, i.dirs);
        let _ = write!(table, "| {} |", i.name);
        for &e in &envs {
            let want = match e {
                Env::Vmem(_) => i.want_vmem,
                _ => i.want,
            };
            let got = run(dir.path(), e, i.added, i.dirs);
            let mark = match &got {
                Outcome::Ok => "ok",
                Outcome::Err(_) => "err",
                Outcome::Fail(_) => "FAIL",
            };
            let ok = allowed(want, &got);
            let _ = write!(table, " {mark}{} |", if ok { "" } else { " (!)" });
            if !ok {
                failed.push(format!(
                    "{} / {}: want {want:?}, got {got:?}",
                    i.name,
                    e.label()
                ));
            }
            eprintln!("{} / {}: {got:?}", i.name, e.label());
        }
        table.push('\n');
    }
    println!("{table}");
    assert!(
        failed.is_empty(),
        "{} cells failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
