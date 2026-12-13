//! Not committed. For each file listed in argv[1], compares the encoded outline of
//! `outline::parse` in this process with that of `worker::Worker` in a child process.
use nanoanalyzer::{outline, worker};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(worker::WORKER_ARG) {
        drop(ra_ap_syntax::SourceFile::parse(
            "",
            ra_ap_syntax::Edition::Edition2024,
        ));
        worker::serve().unwrap();
        return;
    }
    let list = std::fs::read_to_string(&args[1]).unwrap();
    let mut w = worker::Worker::new();
    let (mut files, mut same, mut refused, mut differ, mut bytes_total) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    for path in list.lines() {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        files += 1;
        bytes_total += bytes.len() as u64;
        let a = outline::parse(&bytes)
            .map(|o| o.encode())
            .map_err(|e| e.to_string());
        let b = w.outline(&bytes).map_err(|e| e.to_string());
        if a == b {
            if a.is_ok() {
                same += 1
            } else {
                refused += 1;
                eprintln!("REFUSED(both) {path}: {:?}", a.err())
            }
        } else {
            differ += 1;
            eprintln!("DIFF {path}");
        }
    }
    println!(
        "files {files} bytes {bytes_total} identical {same} refused-identically {refused} differ {differ}"
    );
}
