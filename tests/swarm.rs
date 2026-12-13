//! `swarm`: collisions between branches, merge order and rebases, on small repositories.

use std::{fs, path::Path, process::Command};

use nanoanalyzer::{
    source::GitSource,
    store::Store,
    swarm::{Refs, Report, Scope},
    symtree::Index,
};
use tempfile::TempDir;

/// A throwaway git repository with branches.
struct Repo {
    dir: TempDir,
}

impl Repo {
    fn new(files: &[(&str, &str)]) -> Repo {
        let repo = Repo {
            dir: TempDir::new().unwrap(),
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.commit(files);
        repo
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.path())
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Writes the files (an empty text removes one) and commits on the current branch.
    fn commit(&self, files: &[(&str, &str)]) {
        for (path, text) in files {
            let p = self.path().join(path);
            if text.is_empty() {
                fs::remove_file(p).unwrap();
            } else {
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, text).unwrap();
            }
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "c"]);
    }

    /// A branch off main with one commit of `files`.
    fn branch(&self, name: &str, files: &[(&str, &str)]) {
        self.git(&["checkout", "-q", "-b", name, "main"]);
        self.commit(files);
        self.git(&["checkout", "-q", "main"]);
    }

    fn swarm(&self, refs: &[&str]) -> Report {
        let store = TempDir::new().unwrap();
        let git = GitSource::open(self.path()).unwrap();
        let resolved = Refs {
            base: "main".into(),
            refs: refs.iter().map(|r| r.to_string()).collect(),
        }
        .resolve(&git)
        .unwrap();
        let mut ix = Index::new(
            GitSource::open(self.path()).unwrap(),
            Store::open(store.path()),
        );
        resolved
            .diff(&mut ix, |c| git.resolve_tree(c))
            .unwrap()
            .join()
            .confirm(&mut ix, |c| git.resolve_tree(c))
            .unwrap()
            .report()
    }
}

/// Collisions as `class a b item_a item_b`, with each item's qualified name.
fn collisions(r: &Report) -> Vec<String> {
    let d = &r.joined.diffed;
    r.joined
        .collisions
        .iter()
        .map(|c| {
            format!(
                "{:?} {} {} {} {}",
                c.class, c.a, c.b, d.keys[c.key_a as usize].name, d.keys[c.key_b as usize].name
            )
        })
        .collect()
}

const LIB: &str = "pub fn parse(x: u8) -> u8 { x }\n\npub fn other() {}\n\n\
                   pub struct Foo;\n\nimpl Foo {\n    pub fn a(&self) {}\n}\n";

#[test]
fn same_item_signature_change_lands_first() {
    let repo = Repo::new(&[("src/lib.rs", LIB)]);
    repo.branch(
        "body",
        &[("src/lib.rs", &LIB.replace("{ x }", "{ x + 1 }"))],
    );
    repo.branch(
        "sig",
        &[("src/lib.rs", &LIB.replace("x: u8) -> u8", "x: u16) -> u8"))],
    );
    let r = repo.swarm(&["body", "sig"]);
    assert_eq!(collisions(&r), ["SameItem 0 1 parse parse"]);
    // The branch that changes the signature lands first; the other rebases onto it.
    assert_eq!(r.order, [1, 0]);
    assert_eq!(
        r.rebases
            .iter()
            .map(|x| (x.branch, x.onto))
            .collect::<Vec<_>>(),
        [(0, 1)]
    );
}

#[test]
fn same_container_impl_and_use_group() {
    let repo = Repo::new(&[("src/lib.rs", LIB)]);
    repo.branch(
        "x",
        &[(
            "src/lib.rs",
            &format!(
                "use std::fmt;\n{}",
                LIB.replace("fn a(&self) {}", "fn a(&self) {}\n    pub fn b(&self) {}")
            ),
        )],
    );
    repo.branch(
        "y",
        &[(
            "src/lib.rs",
            &format!(
                "use std::io;\n{}",
                LIB.replace("fn a(&self) {}", "fn a(&self) {}\n    pub fn c(&self) {}")
            ),
        )],
    );
    let r = repo.swarm(&["x", "y"]);
    assert_eq!(
        collisions(&r),
        [
            "SameContainer 0 1 std::fmt std::io",
            "SameContainer 0 1 Foo::b Foo::c"
        ]
    );
    let d = &r.joined.diffed;
    let scopes: Vec<Scope> = r
        .joined
        .collisions
        .iter()
        .map(|c| d.keys[c.key_a as usize].scope)
        .collect();
    assert_eq!(scopes, [Scope::Use, Scope::Item]);
}

#[test]
fn items_added_to_one_file_module_collide_by_file() {
    let repo = Repo::new(&[("src/lib.rs", LIB)]);
    repo.branch("x", &[("src/lib.rs", &format!("{LIB}\npub fn x() {{}}\n"))]);
    repo.branch("y", &[("src/lib.rs", &format!("{LIB}\npub fn y() {{}}\n"))]);
    let r = repo.swarm(&["x", "y"]);
    assert_eq!(collisions(&r), ["SameContainer 0 1 x y"]);
    let k = &r.joined.diffed.keys[r.joined.collisions[0].key_a as usize];
    assert_eq!(k.scope, Scope::File);
    assert_eq!(k.container, "crate");
}

#[test]
fn semantic_signature_change_and_new_caller() {
    let repo = Repo::new(&[("src/lib.rs", LIB), ("src/use.rs", "pub fn u() {}\n")]);
    repo.branch(
        "caller",
        &[(
            "src/use.rs",
            "pub fn u() {}\n\npub fn v() -> u8 { crate::parse(1) }\n",
        )],
    );
    repo.branch(
        "sig",
        &[("src/lib.rs", &LIB.replace("x: u8) -> u8", "x: u16) -> u8"))],
    );
    repo.branch("disjoint", &[("src/other.rs", "pub fn z() {}\n")]);
    let r = repo.swarm(&["caller", "disjoint", "sig"]);
    assert_eq!(collisions(&r), ["Semantic 2 0 parse v"]);
    // Signature changer, then its dependent, then the disjoint branch.
    assert_eq!(r.order, [2, 0, 1]);
}

#[test]
fn associated_item_needs_its_owner_for_a_semantic_collision() {
    let repo = Repo::new(&[("src/lib.rs", LIB), ("src/use.rs", "pub fn u() {}\n")]);
    repo.branch(
        "sig",
        &[(
            "src/lib.rs",
            &LIB.replace("fn a(&self) {}", "fn a(&self, n: u8) {}"),
        )],
    );
    // Names `a` but not `Foo`: not a use of `Foo::a`.
    repo.branch("other", &[("src/use.rs", "pub fn u() { let a = 1; }\n")]);
    // Names both.
    repo.branch(
        "user",
        &[("src/use.rs", "pub fn u(f: &crate::Foo) { f.a() }\n")],
    );
    let r = repo.swarm(&["sig", "other", "user"]);
    // Both other branches change `u`: that is a same-item collision.
    assert_eq!(
        collisions(&r),
        ["SameItem 1 2 u u", "Semantic 0 2 Foo::a u"]
    );
}

#[test]
fn ids_follow_the_base_side_of_renamed_files_and_moves() {
    let repo = Repo::new(&[(
        "src/a.rs",
        "pub fn f() -> u8 { 1 }\npub fn g() {}\npub fn h() {}\n",
    )]);
    // Renames the file and edits `f`.
    repo.branch(
        "rename",
        &[
            ("src/a.rs", ""),
            (
                "src/b.rs",
                "pub fn f() -> u8 { 2 }\npub fn g() {}\npub fn h() {}\n",
            ),
        ],
    );
    // Edits `f` in place.
    repo.branch(
        "edit",
        &[(
            "src/a.rs",
            "pub fn f() -> u8 { 3 }\npub fn g() {}\npub fn h() {}\n",
        )],
    );
    // Moves `g` to another file unchanged.
    repo.branch(
        "move",
        &[
            ("src/a.rs", "pub fn f() -> u8 { 1 }\npub fn h() {}\n"),
            ("src/c.rs", "pub fn g() {}\n"),
        ],
    );
    let r = repo.swarm(&["rename", "edit", "move"]);
    let c = collisions(&r);
    assert!(c.contains(&"SameItem 0 1 f f".to_string()), "{c:?}");
    let d = &r.joined.diffed;
    let f = d.keys.iter().find(|k| k.name == "f").unwrap();
    assert_eq!(f.id, "crate::a::f#fn");
    assert_eq!(f.short_id().len(), 10);
    // The move leaves a row at the old place, so editing `g` in place would collide.
    assert!(d.keys.iter().any(|k| k.id == "crate::a::g#fn"));
    assert!(d.keys.iter().any(|k| k.id == "crate::c::g#fn"));
}

#[test]
fn disjoint_branches_do_not_collide() {
    let repo = Repo::new(&[("src/lib.rs", LIB), ("src/b.rs", "pub fn b() {}\n")]);
    repo.branch("x", &[("src/lib.rs", &LIB.replace("{ x }", "{ x + 1 }"))]);
    repo.branch("y", &[("src/b.rs", "pub fn b() { loop {} }\n")]);
    let r = repo.swarm(&["x", "y"]);
    assert!(r.joined.collisions.is_empty());
    assert!(r.rebases.is_empty());
    assert_eq!(r.order, [0, 1]);
    assert_eq!(r.joined.diffed.rows.len(), 2);
}

#[test]
fn semantic_class_is_heuristic_in_json() {
    let repo = Repo::new(&[("src/lib.rs", LIB), ("src/use.rs", "pub fn u() {}\n")]);
    repo.branch(
        "agent/sig",
        &[("src/lib.rs", &LIB.replace("x: u8) -> u8", "x: u16) -> u8"))],
    );
    repo.branch(
        "agent/caller",
        &[("src/use.rs", "pub fn u() -> u8 { crate::parse(1) }\n")],
    );
    let store = TempDir::new().unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_nanoanalyzer"))
            .arg("-C")
            .arg(repo.path())
            .args(args)
            .env("NANOANALYZER_STORE", store.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let json = run(&[
        "--format",
        "json",
        "swarm",
        "main",
        "--refs",
        "refs/heads/agent/*",
    ]);
    assert!(json.starts_with(
        r#"{"version":2,"command":"swarm","base":"main","refs":["refs/heads/agent/caller","refs/heads/agent/sig"],"#
    ));
    assert!(
        json.contains(r#""class":"semantic","heuristic":true,"a":1,"b":0"#),
        "{json}"
    );
    assert!(json.contains(r#""merge_order":[1,0]"#), "{json}");
    assert!(
        json.contains(r#""rebases":[{"branch":0,"onto":1,"classes":["semantic"]}]"#),
        "{json}"
    );
    let text = run(&["swarm", "main", "agent/caller", "agent/sig"]);
    assert!(text.contains("merge order: b1 b0\n"), "{text}");
    assert!(text.contains("rebase b0 onto b1  [semantic]\n"), "{text}");
    assert!(text.contains("(heuristic)"), "{text}");
}

#[test]
fn a_ref_with_no_common_history_is_an_error() {
    let repo = Repo::new(&[("src/lib.rs", LIB)]);
    repo.git(&["checkout", "-q", "--orphan", "lone"]);
    repo.commit(&[("src/lib.rs", "pub fn z() {}\n")]);
    repo.git(&["checkout", "-q", "main"]);
    let git = GitSource::open(repo.path()).unwrap();
    let err = Refs {
        base: "main".into(),
        refs: vec!["lone".into()],
    }
    .resolve(&git)
    .err()
    .unwrap();
    assert_eq!(err.to_string(), "`lone` has no common history with `main`");
}

/// na-swarm-1: two branches that edit the same two methods got a same-container collision for
/// every ordered pair of those methods, on top of the two same-item ones.
#[test]
fn shared_items_only_give_same_item_collisions() {
    let base = "pub struct Foo;\n\nimpl Foo {\n    pub fn a(&self) -> u8 { 1 }\n\n    \
                pub fn b(&self) -> u8 { 2 }\n}\n";
    let repo = Repo::new(&[("src/lib.rs", base)]);
    let edit = |n: &str| {
        base.replace("{ 1 }", &format!("{{ 1{n} }}"))
            .replace("{ 2 }", &format!("{{ 2{n} }}"))
    };
    repo.branch("x", &[("src/lib.rs", &edit("0"))]);
    repo.branch("y", &[("src/lib.rs", &edit("1"))]);
    let r = repo.swarm(&["x", "y"]);
    assert_eq!(
        collisions(&r),
        ["SameItem 0 1 Foo::a Foo::a", "SameItem 0 1 Foo::b Foo::b"]
    );
}

/// na-swarm-1: a signature change named by several items of another branch is one semantic
/// collision for that pair, not one per item.
#[test]
fn one_semantic_collision_per_changed_item_and_pair() {
    let repo = Repo::new(&[("src/lib.rs", LIB), ("src/use.rs", "pub fn u() {}\n")]);
    repo.branch(
        "sig",
        &[("src/lib.rs", &LIB.replace("x: u8) -> u8", "x: u16) -> u8"))],
    );
    repo.branch(
        "callers",
        &[(
            "src/use.rs",
            "pub fn u() {}\npub fn v() -> u8 { crate::parse(1) }\npub fn w() -> u8 { crate::parse(2) }\n",
        )],
    );
    let r = repo.swarm(&["sig", "callers"]);
    assert_eq!(collisions(&r), ["Semantic 0 1 parse v"]);
}

/// na-swarm-2: a file that one branch removes did not meet another branch's edit of its `use`
/// lines, which git reports as a modify/delete conflict (reth PRs 25916 and 25002,
/// `crates/storage/provider/src/writer/mod.rs`). The `use` edges of a removed file are counted,
/// not listed.
#[test]
fn a_removed_file_meets_any_change_in_it() {
    let repo = Repo::new(&[
        ("src/lib.rs", LIB),
        ("src/w.rs", "use std::fmt;\n\npub fn w() {}\n"),
    ]);
    repo.branch("remove", &[("src/w.rs", "")]);
    repo.branch("edit", &[("src/w.rs", "use std::io;\n\npub fn w() {}\n")]);
    let r = repo.swarm(&["remove", "edit"]);
    let c = collisions(&r);
    assert!(
        c.iter().any(|c| c.starts_with("SameItem 0 1 src/w.rs ")),
        "{c:?}"
    );
}

/// na-swarm-2: two branches that add the same file with different items conflict in git
/// (add/add), and shared no item id.
#[test]
fn two_branches_adding_one_file_collide() {
    let repo = Repo::new(&[("src/lib.rs", LIB)]);
    repo.branch("x", &[("src/new.rs", "pub fn x() {}\n")]);
    repo.branch("y", &[("src/new.rs", "pub fn y() {}\n")]);
    let r = repo.swarm(&["x", "y"]);
    let c = collisions(&r);
    assert!(
        c.contains(&"SameItem 0 1 src/new.rs src/new.rs".to_string()),
        "{c:?}"
    );
}

/// na-swarm-3: a ref named twice, as by a positional argument and a `--refs` pattern that also
/// matches it, was two branches that collide on every item they change.
#[test]
fn a_ref_named_twice_is_one_branch() {
    let repo = Repo::new(&[("src/lib.rs", LIB)]);
    repo.branch(
        "agent/x",
        &[("src/lib.rs", &LIB.replace("{ x }", "{ x + 1 }"))],
    );
    let r = repo.swarm(&["agent/x", "refs/heads/agent/x"]);
    assert_eq!(r.joined.diffed.branches.len(), 1);
    assert!(r.joined.collisions.is_empty());
}

/// na-swarm-4: a trait method's new signature did not meet a new impl of the trait in another
/// branch. Since container keys drop spaces (`<Bar as Tr>` keys as `<BarasTr>`), the trait
/// was not found in the impl's container. (With a path, `<Bar as crate::Tr>`, the last
/// segment of the key was still `Tr>`, so only an imported trait shows it.)
#[test]
fn a_trait_method_change_meets_a_new_impl_of_the_trait() {
    let lib = "pub trait Tr {\n    fn m(&self);\n}\n";
    let repo = Repo::new(&[("src/lib.rs", lib), ("src/b.rs", "pub struct Bar;\n")]);
    repo.branch(
        "sig",
        &[(
            "src/lib.rs",
            &lib.replace("fn m(&self)", "fn m(&self, n: u8)"),
        )],
    );
    repo.branch(
        "impl",
        &[(
            "src/b.rs",
            "use crate::Tr;\n\npub struct Bar;\n\nimpl Tr for Bar {\n    fn m(&self) {}\n}\n",
        )],
    );
    let r = repo.swarm(&["sig", "impl"]);
    assert_eq!(collisions(&r), ["Semantic 0 1 Tr::m <Bar as Tr>::m"]);
}

#[test]
fn a_semantic_collision_needs_a_use_that_can_resolve_to_the_item() {
    let new = "pub fn new(x: u8) -> u8 {\n    x\n}\n";
    let repo = Repo::new(&[
        (
            "Cargo.toml",
            "[package]\nname = \"k\"\nedition = \"2021\"\n",
        ),
        ("src/lib.rs", "pub mod a;\npub mod b;\nmod u;\n"),
        ("src/a.rs", new),
        ("src/b.rs", new),
        ("src/u.rs", "pub fn u() {}\n"),
    ]);
    repo.branch("sig", &[("src/a.rs", &new.replace("u8)", "u16)"))]);
    let call = |f: &str, m: &str| {
        format!("pub fn u() {{}}\npub fn {f}() -> u8 {{\n    crate::{m}::new(1)\n}}\n")
    };
    repo.branch("other", &[("src/u.rs", &call("v", "b"))]);
    repo.branch("same", &[("src/u.rs", &call("w", "a"))]);
    let r = repo.swarm(&["sig", "other", "same"]);
    let semantic: Vec<String> = collisions(&r)
        .into_iter()
        .filter(|c| c.starts_with("Semantic"))
        .collect();
    assert_eq!(semantic, ["Semantic 0 2 new w"]);
    assert_eq!(r.joined.unconfirmed, 1);
}
