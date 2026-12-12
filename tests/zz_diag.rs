//! Diagnostic for r4-na-1: which `ulimit -v` values let `index HEAD` run.
use std::process::Command;

#[cfg(target_os = "linux")]
#[test]
fn address_space_limits() {
    let dir = tempfile::TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
    };
    git(&["init", "-q"]);
    std::fs::write(dir.path().join("a.rs"), "pub fn a() {}\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "c"]);
    for kb in [
        "unlimited", "100000", "200000", "400000", "1000000", "1100000", "1200000", "1400000",
        "1600000", "1800000", "2000000", "2200000", "2400000",
    ] {
        let store = tempfile::TempDir::new().unwrap();
        let out = Command::new("sh")
            .arg("-c")
            .arg(r#"ulimit -v "$0" && exec "$@""#)
            .arg(kb)
            .arg(env!("CARGO_BIN_EXE_nanoanalyzer"))
            .arg("-C")
            .arg(dir.path())
            .args(["index", "HEAD"])
            .env("NANOANALYZER_STORE", store.path())
            .output()
            .unwrap();
        println!(
            "DIAG ulimit -v {kb}: {:?} {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
}
