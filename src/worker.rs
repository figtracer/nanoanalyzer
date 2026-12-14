//! Parsing in a child process, so that a stack overflow in the parser cannot abort a command.
//!
//! The parser recurses with the nesting of the code. [`outline::checked_text`] refuses code
//! whose [nesting bound](crate::nesting) is over the limit, but that bound is read from tokens
//! and follows the parser's recursion only as far as it was checked: a shape that it misses
//! can still overflow the parse thread's stack. Rust then aborts the whole process. So the CLI
//! parses in a child process, the same binary run with [`WORKER_ARG`], which it starts at the
//! first file it parses and keeps for the rest of the command. The child also makes the
//! nesting check, so that an outline lexes each file once (see [`outline::parse_text`]). If
//! the child dies, the file that it was parsing goes to a fresh child, since `ra_ap_syntax`
//! frees trees on a thread of its own a while after they were parsed, and a child may die
//! freeing the tree of a file whose outline it has already sent. If a fresh child dies too, the file fails with one
//! line, for example `src/x.rs: the parser overflowed its stack`, and the command stops as for
//! a refused file. There is no deadline: a slow parse is slow in either process, and a deadline
//! would make the result depend on the load of the machine.
//!
//! The child runs [`outline::parse_text`] and returns `Outline::encode` of its result, so its
//! records are byte-identical to those of [`outline::parse`].
//!
//! Protocol: the parent writes the text of each file as an 8-byte little-endian length and the
//! bytes. The child answers with one status byte (0: an encoded outline, 1: an error message,
//! 2: a refused file, see [`refused_body`]), an 8-byte length and the bytes. The child exits when its input ends, or soon after its
//! parent ends, even in the middle of a parse.

use std::{
    io::{self, BufReader, BufWriter, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread::JoinHandle,
    time::Duration,
};

use crate::{
    api, facts,
    macros::Macros,
    marks,
    outline::{self, Refused},
    store::Space,
};

/// The hidden argument that makes the binary a parse process, which [`serve`] runs.
pub const WORKER_ARG: &str = "__parse-worker";

/// The hidden argument of a child process that answers with facts records instead.
pub const FACTS_WORKER_ARG: &str = "__facts-worker";
/// As [`FACTS_WORKER_ARG`], for facts with the marks of macro expansion.
pub const MACRO_FACTS_WORKER_ARG: &str = "__macro-facts-worker";

/// The hidden argument of a child process that answers with marks records.
pub const MARKS_WORKER_ARG: &str = "__marks-worker";

/// The hidden argument of a child process that answers with API surface records.
pub const API_WORKER_ARG: &str = "__api-worker";

/// What a parse process derives from each file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Outline,
    Facts,
    /// Facts with the marks of macro expansion.
    MacroFacts,
    Marks,
    Api,
}

impl Job {
    /// The job that a hidden argument names.
    pub fn of_arg(arg: &std::ffi::OsStr) -> Option<Job> {
        [
            Job::Outline,
            Job::Facts,
            Job::MacroFacts,
            Job::Marks,
            Job::Api,
        ]
        .into_iter()
        .find(|j| arg == j.arg())
    }

    fn arg(self) -> &'static str {
        match self {
            Job::Outline => WORKER_ARG,
            Job::Facts => FACTS_WORKER_ARG,
            Job::MacroFacts => MACRO_FACTS_WORKER_ARG,
            Job::Marks => MARKS_WORKER_ARG,
            Job::Api => API_WORKER_ARG,
        }
    }

    /// Where the job's records are stored.
    pub fn space(self) -> Space {
        match self {
            Job::Outline => Space::Outline,
            Job::Facts => Space::Facts,
            Job::MacroFacts => Space::MacroFacts,
            Job::Marks => Space::Marks,
            Job::Api => Space::Api,
        }
    }

    /// The encoded record of a file, parsed in this process.
    pub fn parse(self, bytes: &[u8]) -> io::Result<Vec<u8>> {
        self.record(&outline::text_of(bytes)?)
    }

    /// The encoded record of a file's text, refused as [`outline::checked_text`] refuses it.
    /// The outline reads the nesting bound from the tokens that it parses.
    fn record(self, text: &str) -> io::Result<Vec<u8>> {
        if self != Job::Outline {
            outline::check_nesting(text)?;
        }
        Ok(match self {
            Job::Outline => outline::parse_text(text)?.encode(),
            Job::Facts => facts::parse_text(text)?.encode(),
            Job::MacroFacts => facts::parse_text_with(text, Macros::On)?.encode(),
            Job::Marks => marks::parse_text(text)?.encode(),
            Job::Api => api::parse_text(text)?.encode(),
        })
    }
}

/// The most bytes of the child's stderr kept to explain its death.
const STDERR_KEPT: usize = 64 << 10;

/// The environment variable that gives the child the pid of its parent.
const PARENT_ENV: &str = "NANOANALYZER_PARSE_PARENT";

/// How often the child checks that its parent still runs.
const PARENT_POLL: Duration = Duration::from_millis(100);

/// Parses files in a child process; see the [module docs](self).
pub struct Worker {
    job: Job,
    running: Option<Running>,
    /// Child processes started so far.
    started: u64,
}

struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    stderr: Option<JoinHandle<Vec<u8>>>,
    /// Files that this child has parsed.
    files: u64,
}

impl Default for Worker {
    fn default() -> Self {
        Self::new()
    }
}

impl Worker {
    /// A worker that starts its child process when it first parses.
    pub fn new() -> Worker {
        Worker::of(Job::Outline)
    }

    /// A worker for `job`.
    pub fn of(job: Job) -> Worker {
        Worker {
            job,
            running: None,
            started: 0,
        }
    }

    /// Starts the child process now if it is not running. Children started from several
    /// threads at once can inherit each other's pipes, on systems that mark a new pipe
    /// close-on-exec in a second step, and then never see their input close; start them from
    /// one thread.
    pub fn start(&mut self) -> io::Result<()> {
        if self.running.is_none() {
            self.started += 1;
            self.running = Some(Running::start(self.job)?);
        }
        Ok(())
    }

    /// The child processes started so far: one for the first file, one more after each death.
    pub fn processes_started(&self) -> u64 {
        self.started
    }

    /// The encoded record of a file: for outlines, [`outline::parse`] and `Outline::encode`,
    /// with the same records and errors, except that a parser that dies fails with one line.
    pub fn record(&mut self, bytes: &[u8]) -> io::Result<Vec<u8>> {
        let text = outline::text_of(bytes)?;
        loop {
            let running = match &mut self.running {
                Some(r) => r,
                None => {
                    self.started += 1;
                    self.running.insert(Running::start(self.job)?)
                }
            };
            let fresh = running.files == 0;
            match running.round_trip(text.as_bytes()) {
                Ok(Ok(outline)) => {
                    running.files += 1;
                    return Ok(outline);
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    let error = self.running.take().map(Running::died);
                    // `ra_ap_syntax` frees trees on a thread of its own, a while after they
                    // were parsed, so a child that had parsed other files may have died
                    // freeing one of theirs. Their outlines were complete. Only a fresh child
                    // that dies on this file blames it.
                    if fresh {
                        return Err(error.unwrap_or_else(|| io::Error::other("no parse process")));
                    }
                }
            }
        }
    }
}

/// The program to run as the child: this binary. On Linux, `/proc/self/exe` names the file
/// that this process runs, even after it was replaced or deleted.
fn program() -> io::Result<PathBuf> {
    let proc = PathBuf::from("/proc/self/exe");
    if cfg!(target_os = "linux") && proc.exists() {
        return Ok(proc);
    }
    std::env::current_exe()
}

impl Running {
    fn start(job: Job) -> io::Result<Running> {
        let fail =
            |e: io::Error| io::Error::new(e.kind(), format!("cannot start the parse process: {e}"));
        let mut child = Command::new(program().map_err(fail)?)
            .arg(job.arg())
            .env(PARENT_ENV, std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(fail)?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().map(BufReader::new);
        let mut err = child.stderr.take().expect("piped");
        // The child writes to stderr only when it dies, but a reader keeps it from blocking on a
        // full pipe, whatever it writes.
        let stderr = std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(move || {
                let mut kept = Vec::new();
                let mut buf = [0u8; 4096];
                while let Ok(n @ 1..) = err.read(&mut buf) {
                    let room = STDERR_KEPT.saturating_sub(kept.len());
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
                kept
            });
        let mut running = Running {
            child,
            stdin,
            stdout,
            stderr: None,
            files: 0,
        };
        // On failure, dropping `running` closes the child's input and waits for it.
        running.stderr = Some(stderr.map_err(fail)?);
        Ok(running)
    }

    /// Sends one file and reads the answer. An error means that the child is gone or broke the
    /// protocol.
    fn round_trip(&mut self, text: &[u8]) -> io::Result<io::Result<Vec<u8>>> {
        let stdin = self.stdin.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        stdin.write_all(&(text.len() as u64).to_le_bytes())?;
        stdin.write_all(text)?;
        stdin.flush()?;
        let stdout = self.stdout.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        let mut status = [0u8];
        stdout.read_exact(&mut status)?;
        let body = read_frame(stdout)?;
        let message = || String::from_utf8_lossy(&body).into_owned();
        match status[0] {
            0 => Ok(Ok(body)),
            1 => Ok(Err(io::Error::other(message()))),
            2 => Ok(Err(refused_from(&body).ok_or(io::ErrorKind::InvalidData)?)),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    /// The error for the file that the child was parsing when it died or broke the protocol.
    fn died(mut self) -> io::Error {
        // Closing both pipes ends a child that is still running: it reads the end of its input,
        // or fails to write.
        self.stdin = None;
        self.stdout = None;
        let status = self.child.wait();
        let stderr = self
            .stderr
            .take()
            .and_then(|t| t.join().ok())
            .unwrap_or_default();
        let stderr = String::from_utf8_lossy(&stderr);
        let reason = match status {
            _ if stderr.contains("has overflowed its stack") => {
                "the parser overflowed its stack".to_string()
            }
            // The child's own one-line errors, such as `out of memory (allocating N bytes)`.
            _ if let Some(line) = stderr
                .lines()
                .rev()
                .find_map(|l| l.strip_prefix("nanoanalyzer: ")) =>
            {
                line.to_string()
            }
            Ok(status) => match signal(&status) {
                Some(sig) => format!("the parse process was killed by signal {sig}"),
                None => format!("the parse process failed ({status})"),
            },
            Err(e) => format!("the parse process failed ({e})"),
        };
        let path = String::new();
        io::Error::other(Refused {
            path,
            line: None,
            reason,
        })
    }
}

impl Drop for Running {
    /// Ends the child: it exits when its input ends.
    fn drop(&mut self) {
        self.stdin = None;
        let _ = self.child.wait();
    }
}

/// Ends this process soon after its parent ends. The child notices the end of its input only
/// between files, so a parent killed during a long parse would leave it running, with its
/// memory, until that parse ends. A thread checks that the parent still runs, and ends the
/// process when it is gone: a child whose parent ended has another parent. Best effort: if the
/// thread cannot start, the child still ends at its next read or write.
#[cfg(unix)]
fn exit_with_parent() {
    use std::os::unix::process::parent_id;
    unsafe extern "C" {
        fn _exit(status: std::ffi::c_int) -> !;
    }
    let parent = std::env::var(PARENT_ENV)
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(parent_id);
    let _ = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            loop {
                if parent_id() != parent {
                    // SAFETY: `_exit` ends the process at once; no one reads its output now.
                    unsafe { _exit(1) }
                }
                std::thread::sleep(PARENT_POLL);
            }
        });
}

#[cfg(not(unix))]
fn exit_with_parent() {}

#[cfg(unix)]
fn signal(status: &std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(not(unix))]
fn signal(_: &std::process::ExitStatus) -> Option<i32> {
    None
}

/// A refused file as an answer: its line (0 for none) as 4 little-endian bytes, and the reason.
fn refused_body(r: &Refused) -> Vec<u8> {
    let mut body = r.line.unwrap_or(0).to_le_bytes().to_vec();
    body.extend_from_slice(r.reason.as_bytes());
    body
}

/// The error of a [`refused_body`], as [`outline::checked_text`] gives it.
fn refused_from(body: &[u8]) -> Option<io::Error> {
    let (line, reason) = body.split_first_chunk::<4>()?;
    let line = Some(u32::from_le_bytes(*line)).filter(|&l| l != 0);
    let reason = String::from_utf8_lossy(reason).into_owned();
    let path = String::new();
    Some(io::Error::new(
        io::ErrorKind::InvalidData,
        Refused { path, line, reason },
    ))
}

fn read_frame(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 8];
    r.read_exact(&mut len)?;
    read_body(r, len)
}

fn read_body(r: &mut impl Read, len: [u8; 8]) -> io::Result<Vec<u8>> {
    let len = usize::try_from(u64::from_le_bytes(len))
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let mut body = Vec::new();
    r.take(len as u64).read_to_end(&mut body)?;
    if body.len() != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(body)
}

/// The parse process: reads files from stdin and writes their outlines to stdout, until stdin
/// ends. See the [module docs](self).
pub fn serve(job: Job) -> io::Result<()> {
    exit_with_parent();
    let mut input = io::stdin().lock();
    let mut out = BufWriter::new(io::stdout().lock());
    loop {
        let mut len = [0u8; 8];
        match input.read_exact(&mut len) {
            // The end of the input ends the process.
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            r => r?,
        }
        let text = read_body(&mut input, len)?;
        let text = String::from_utf8(text).map_err(|_| io::ErrorKind::InvalidData)?;
        let (status, body) = match job.record(&text) {
            Ok(record) => (0u8, record),
            Err(e) => match e.get_ref().and_then(|e| e.downcast_ref::<Refused>()) {
                Some(r) => (2u8, refused_body(r)),
                None => (1u8, e.to_string().into_bytes()),
            },
        };
        out.write_all(&[status])?;
        out.write_all(&(body.len() as u64).to_le_bytes())?;
        out.write_all(&body)?;
        out.flush()?;
        // Test hook, in test builds only: die after each answer, as when the thread of
        // `ra_ap_syntax` that frees trees overflows its stack after the outline was sent.
        #[cfg(debug_assertions)]
        if std::env::var_os("NANOANALYZER_TEST_ABORT_AFTER_ANSWER").is_some() {
            std::process::abort();
        }
    }
}
