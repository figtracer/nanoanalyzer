#[cfg(unix)]
use std::alloc::{GlobalAlloc, Layout, System};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

use nanoanalyzer::{cli, worker};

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
    // space for each. Most threads here never allocate at the same time, and under an
    // address-space limit (`ulimit -v`) those reservations took the room of the heap. One arena
    // for all threads; `outline::on_parse_stacks` allows one per thread that it starts.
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
        .stack_size(cli::COMMAND_STACK)
        .spawn(move || cli::run(args))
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
