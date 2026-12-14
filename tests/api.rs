//! `api`: the semver class of each change to a crate's public API.

use std::{fs, path::Path, process::Command};

use tempfile::TempDir;

struct Repo {
    dir: TempDir,
    store: TempDir,
}

impl Repo {
    /// A repository with a commit of the crate at version `0.1.0` with `lib` as its root, then
    /// a commit at `version` with `next`.
    fn pair(lib: &str, version: &str, next: &str) -> Repo {
        let repo = Repo {
            dir: TempDir::new().unwrap(),
            store: TempDir::new().unwrap(),
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.commit("0.1.0", lib);
        repo.commit(version, next);
        repo
    }

    fn commit(&self, version: &str, lib: &str) {
        let manifest =
            format!("[package]\nname = \"k\"\nversion = \"{version}\"\nedition = \"2021\"\n");
        for (path, text) in [("Cargo.toml", manifest.as_str()), ("src/lib.rs", lib)] {
            let p = self.dir.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "c"]);
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.dir.path())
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
        String::from_utf8(out.stdout).unwrap()
    }

    /// The findings of `api HEAD~1..HEAD`, one `class rule path` line each.
    fn findings(&self) -> Vec<String> {
        let out = run_in(self.dir.path(), self.store.path(), &["api", "HEAD~1..HEAD"]);
        let mut got: Vec<String> = out
            .lines()
            .filter(|l| l.starts_with("  "))
            .map(|l| {
                // `class  kind  path  rule: detail`, columns apart by two spaces or more.
                let w: Vec<&str> = l
                    .split("  ")
                    .map(str::trim)
                    .filter(|w| !w.is_empty())
                    .collect();
                let rule = w[3].split(':').next().unwrap_or("");
                format!("{} {} {}", w[0], rule, w[2])
            })
            .collect();
        got.sort();
        got
    }

    fn head(&self) -> String {
        let out = run_in(self.dir.path(), self.store.path(), &["api", "HEAD~1..HEAD"]);
        out.lines().next().unwrap_or("").to_string()
    }
}

fn run_in(dir: &Path, store: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("NANOANALYZER_STORE", store)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn findings(lib: &str, next: &str) -> Vec<String> {
    Repo::pair(lib, "0.1.1", next).findings()
}

#[test]
fn removed_and_added_items() {
    let got = findings(
        "pub fn a() {}\npub fn b() {}\n",
        "pub fn a() {}\npub fn c() {}\n",
    );
    assert_eq!(got, ["major removed k::b", "minor added k::c"]);
}

#[test]
fn private_items_are_not_api() {
    let got = findings(
        "pub fn a() {}\nfn b() {}\nmod m { pub fn c() {} }\n",
        "pub fn a() {}\n",
    );
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn reexports_give_paths() {
    let lib = "mod inner { pub struct S; }\npub use inner::S;\n";
    let next = "mod inner { pub struct S; pub struct T; }\npub use inner::{S, T};\n";
    assert_eq!(findings(lib, next), ["minor added k::T"]);
}

/// The walk reads root items of a crate whose defs include owned items (fields): they sort
/// after the items of every scope.
#[test]
fn root_items_beside_owned_items() {
    let lib = "pub struct S { pub x: u8 }\npub trait T { fn f(&self); }\n";
    let next = "pub struct S { pub x: u8 }\n";
    assert_eq!(findings(lib, next), ["major removed k::T"]);
}

#[test]
fn signature_changes() {
    let got = findings("pub fn f(a: u8) {}\n", "pub fn f(a: u8, b: u8) {}\n");
    assert_eq!(got, ["major params-changed k::f"]);
}

#[test]
fn trait_items() {
    let lib = "pub trait T { fn f(&self); }\n";
    let next = "pub trait T { fn f(&self); fn g(&self); fn h(&self) {} }\n";
    let got = findings(lib, next);
    assert_eq!(
        got,
        ["major trait-item-added k::T::g", "minor added k::T::h"]
    );
}

#[test]
fn sealed_trait_items() {
    let lib =
        "mod private { pub trait Sealed {} }\npub trait T: private::Sealed { fn f(&self); }\n";
    let next = "mod private { pub trait Sealed {} }\npub trait T: private::Sealed { fn f(&self); fn g(&self); }\n";
    assert_eq!(findings(lib, next), ["minor trait-item-added k::T::g"]);
}

#[test]
fn fields_and_variants() {
    let lib = "pub struct S { pub a: u8 }\n#[non_exhaustive]\npub struct N { pub a: u8 }\npub enum E { A }\n#[non_exhaustive]\npub enum F { A }\n";
    let next = "pub struct S { pub a: u8, pub b: u8 }\n#[non_exhaustive]\npub struct N { pub a: u8, pub b: u8 }\npub enum E { A, B }\n#[non_exhaustive]\npub enum F { A, B }\n";
    let got = findings(lib, next);
    assert_eq!(
        got,
        [
            "major field-added k::S",
            "major variant-added k::E::B",
            "minor added k::F::B",
            "minor field-added k::N",
        ]
    );
}

#[test]
fn generics() {
    let lib = "pub struct S<T>(T);\npub struct D<T>(T);\n";
    let next = "pub struct S<T, U>(T, U);\npub struct D<T, U = u8>(T, U);\n";
    let got = findings(lib, next);
    assert_eq!(
        got,
        [
            "major generics-changed k::S",
            "minor generics-defaulted k::D"
        ]
    );
}

#[test]
fn relaxed_bound_is_minor() {
    let got = findings("pub fn f<T>(t: &T) {}\n", "pub fn f<T: ?Sized>(t: &T) {}\n");
    assert_eq!(got, ["minor bound-removed k::f"]);
}

#[test]
fn auto_trait_impl_removed_is_unknown() {
    let lib = "pub struct S(*const u8);\nunsafe impl Sync for S {}\n";
    let next = "pub struct S(pub u8);\n";
    let got = findings(lib, next);
    assert_eq!(got, ["unknown removed k::S: Sync"]);
}

#[test]
fn copy_added_is_major() {
    let got = findings(
        "#[derive(Clone)]\npub struct S;\n",
        "#[derive(Clone, Copy)]\npub struct S;\n",
    );
    assert_eq!(got, ["major copy-added k::S: Copy"]);
}

#[test]
fn verdict_against_manifest() {
    let repo = Repo::pair("pub fn a() {}\n", "0.1.1", "pub fn b() {}\n");
    let head = repo.head();
    assert!(
        head.contains("needs major") && head.contains("too small"),
        "{head}"
    );
    let repo = Repo::pair("pub fn a() {}\n", "0.2.0", "pub fn b() {}\n");
    let head = repo.head();
    assert!(
        head.contains("needs major") && head.contains(": enough"),
        "{head}"
    );
}

/// A trait with a required method that names a type with no public path cannot be implemented
/// outside the crate: adding a required item to it is minor, as in indexmap 1.9.3.
#[test]
fn sealed_by_unnameable_type() {
    let lib = "mod m { pub struct Marker; }\npub trait T { fn f(&self); fn marker(&self) -> m::Marker; }\n";
    let next = "mod m { pub struct Marker; }\npub trait T { fn f(&self); fn g(&self); fn marker(&self) -> m::Marker; }\n";
    assert_eq!(findings(lib, next), ["minor trait-item-added k::T::g"]);
}

/// Associated types of impls are not types that a signature names: `Self::Future` does not
/// seal a trait.
#[test]
fn associated_type_names_do_not_seal() {
    let lib = "pub struct W;\npub trait T { type Future; fn f(&self) -> Self::Future; }\nimpl T for W { type Future = u8; fn f(&self) -> u8 { 0 } }\n";
    let next = "pub struct W;\npub trait T { type Future; fn f(&self) -> Self::Future; fn g(&self); }\nimpl T for W { type Future = u8; fn f(&self) -> u8 { 0 } fn g(&self) {} }\n";
    assert_eq!(findings(lib, next), ["major trait-item-added k::T::g"]);
}
