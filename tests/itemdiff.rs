//! `item-diff` edge cases: what counts as a change and what does not.

use std::{fs, process::Command};

use nanoanalyzer::{
    outline,
    query::{self, Change},
};
use tempfile::TempDir;

/// The changes between two versions of one file, in the compact form `+name`, `-name`,
/// `~name s=.. b=.. a=..`, `+use path`, `~toplevel label`.
fn changes(before: &str, after: &str) -> Vec<String> {
    let old = outline::parse(before.as_bytes()).unwrap();
    let new = outline::parse(after.as_bytes()).unwrap();
    query::diff_outlines(&old, &new)
        .iter()
        .map(compact)
        .collect()
}

fn compact(c: &Change) -> String {
    match c {
        Change::Added(it) => format!("+{}", it.qualified_name()),
        Change::Removed(it) => format!("-{}", it.qualified_name()),
        Change::Changed {
            new,
            signature,
            body,
            attrs,
            ..
        } => format!("~{} s={signature} b={body} a={attrs}", new.qualified_name()),
        Change::Moved {
            from,
            new,
            signature,
            attrs,
            ..
        } => format!(
            ">{} from {from} s={signature} a={attrs}",
            new.qualified_name()
        ),
        Change::UseAdded(u) => format!("+use {}", u.path),
        Change::UseRemoved(u) => format!("-use {}", u.path),
        Change::UseChanged { new, .. } => format!("~use {}", new.path),
        Change::TopLevelAdded(t) => format!("+toplevel {}", t.label),
        Change::TopLevelRemoved(t) => format!("-toplevel {}", t.label),
        Change::TopLevelChanged { new, .. } => format!("~toplevel {}", new.label),
    }
}

#[test]
fn one_element_tuple_comma_is_a_change() {
    // `(x,)` is a one-element tuple and `(x)` is `x`: the comma changes the type.
    let before = "pub fn e() -> u8 { let t = (1); t }\n\
                  pub fn t(x: (u8)) {}\n\
                  pub fn p() { let (a) = (1,); }\n\
                  pub fn m() { assert_eq!(x, (1)); }\n";
    let after = "pub fn e() -> u8 { let t = (1,); t }\n\
                 pub fn t(x: (u8,)) {}\n\
                 pub fn p() { let (a,) = (1,); }\n\
                 pub fn m() { assert_eq!(x, (1,)); }\n";
    assert_eq!(
        changes(before, after),
        [
            "~e s=false b=true a=false",
            "~t s=true b=false a=false",
            "~p s=false b=true a=false",
            "~m s=false b=true a=false",
        ]
    );

    // Trailing commas that do not make a tuple are still not changes.
    let before = "pub fn f() { g(a); let t = (a, b); let v = [a]; S { a }; m!(a); n!(h(a)); }\n\
                  pub fn s(x: (u8, u16)) {}\n";
    let after = "pub fn f() { g(a,); let t = (a, b,); let v = [a,]; S { a, }; m!(a,); n!(h(a,)); }\n\
                 pub fn s(x: (u8, u16,)) {}\n";
    assert_eq!(changes(before, after), Vec::<String>::new());
}

#[test]
fn trailing_comma_in_generic_lists_is_not_a_change() {
    // rustfmt's layout for long generic lists ends them with `,` before `>`.
    let one = "impl<A: Clone, B: Clone> Foo<A, B> {\n    \
               fn f(&self) -> HashMap<A, B> {\n        todo!()\n    }\n}\n\
               type T = HashMap<Aaaa, Bbbb>;\n";
    let multi = "impl<\n    A: Clone,\n    B: Clone,\n> Foo<A, B>\n{\n    \
                 fn f(\n        &self,\n    ) -> HashMap<\n        A,\n        B,\n    > {\n        \
                 todo!()\n    }\n}\n\
                 type T = HashMap<\n    Aaaa,\n    Bbbb,\n>;\n";
    assert_eq!(changes(one, multi), Vec::<String>::new());
}

/// Reduced from stateless edc6685645, where four payload structs became calls of a local
/// `macro_rules!` that generates them with the same fields.
const PAYLOADS: &str = "#[derive(Debug, Clone)]\n#[ssz(progressive_container)]\n\
     pub struct V1 {\n    pub parent_hash: Hash32,\n    pub transactions: Transactions,\n}\n\n\
     #[derive(Debug, Clone)]\n#[ssz(progressive_container)]\n\
     pub struct V3 {\n    pub parent_hash: Hash32,\n    pub transactions: Transactions,\n    \
     pub withdrawals: Withdrawals,\n    pub blob_gas_used: u64,\n}\n";

const PAYLOAD_MACRO: &str = "// Keep payloads flat.\nmacro_rules! execution_payload {\n    \
     ($name:ident { $($field:ident: $ty:ty),* $(,)? }) => {\n        \
     #[derive(Debug, Clone)]\n        #[ssz(progressive_container)]\n        \
     pub struct $name {\n            pub parent_hash: Hash32,\n            \
     pub transactions: Transactions,\n            $(pub $field: $ty,)*\n        }\n    };\n}\n\n\
     execution_payload!(V1 {});\n\n\
     execution_payload!(V3 {\n    withdrawals: Withdrawals,\n    blob_gas_used: u64,\n});\n";

#[test]
fn items_generated_by_a_local_macro_are_not_removed() {
    assert_eq!(
        changes(PAYLOADS, PAYLOAD_MACRO),
        [
            "+execution_payload",
            "+toplevel execution_payload!",
            "+toplevel execution_payload!",
        ]
    );

    // A generated item that differs from the item it replaces is a change of that item.
    let narrower = PAYLOAD_MACRO.replace("blob_gas_used: u64,\n})", "blob_gas_used: u32,\n})");
    assert_eq!(
        changes(PAYLOADS, &narrower),
        [
            "+execution_payload",
            "+toplevel execution_payload!",
            "+toplevel execution_payload!",
            "~V3 s=false b=true a=false",
        ]
    );

    // So is a call whose arguments change, and the call itself is a file-level change.
    assert_eq!(
        changes(PAYLOAD_MACRO, &narrower),
        ["~V3 s=false b=true a=false", "~toplevel execution_payload!"]
    );

    // A change to the macro's template changes every item it generates.
    let documented = PAYLOAD_MACRO.replace(
        "        pub struct $name",
        "        /// A payload.\n        pub struct $name",
    );
    assert_eq!(
        changes(PAYLOAD_MACRO, &documented),
        [
            "~execution_payload s=false b=true a=false",
            "~V1 s=false b=false a=true",
            "~V3 s=false b=false a=true",
        ]
    );
}

/// Commits `before`, then `after` in a new repository, and returns the text output of
/// `item-diff HEAD~1 HEAD`.
fn cli_diff(before: &[(&str, &str)], after: &[(&str, &str)]) -> String {
    cli_run(before, after, &["item-diff", "HEAD~1", "HEAD"])
}

/// Commits `before`, then `after` in a new repository, and returns the output of the CLI
/// with `args`.
fn cli_run(before: &[(&str, &str)], after: &[(&str, &str)], args: &[&str]) -> String {
    let repo = TempDir::new().unwrap();
    let store = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo.path())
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
    for (i, files) in [before, after].into_iter().enumerate() {
        if i > 0 {
            git(&["rm", "-rq", "."]);
        }
        for (path, text) in files {
            let p = repo.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        git(&["add", "-A"]);
        git(&["commit", "-q", "--allow-empty", "-m", "c"]);
    }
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
}

#[test]
fn items_moved_to_another_file_are_moves() {
    // Into a file that already existed, one with new docs.
    let diff = cli_diff(
        &[
            (
                "src/a.rs",
                "pub fn keep() {}\npub fn moved(x: u32) -> u32 { x + 1 }\n\
                 impl Foo {\n    pub fn m(&self) -> u8 { 7 }\n}\n",
            ),
            ("src/b.rs", "pub fn other() {}\n"),
        ],
        &[
            ("src/a.rs", "pub fn keep() {}\n"),
            (
                "src/b.rs",
                "pub fn other() {}\n/// Docs.\npub fn moved(x: u32) -> u32 { x + 1 }\n\
                 impl Foo {\n    pub fn m(&self) -> u8 { 7 }\n}\n",
            ),
        ],
    );
    assert_eq!(
        diff,
        "src/b.rs (modified)\n  \
         > fn moved [attrs]  from src/a.rs  :3\n  \
         > impl Foo  from src/a.rs  :4\n  \
         > fn Foo::m  from src/a.rs  :5\n\
         # 1 files: 0 added, 0 removed, 0 changed, 3 moved items\n"
    );

    // Into a new file other than the one a split file is paired with.
    let diff = cli_diff(
        &[(
            "tests/it/eth.rs",
            "use std::fmt;\nuse std::io;\n\
             pub fn a() {}\npub fn b() {}\npub fn c() -> u32 { 1 }\npub fn d() -> u8 { 4 }\n",
        )],
        &[
            (
                "tests/it/eth/wire.rs",
                "use std::fmt;\nuse super::helpers;\n\
                 pub fn a() {}\npub fn b() {}\npub fn c() -> u32 { 2 }\n",
            ),
            (
                "tests/it/eth/nodes.rs",
                "use std::sync::Arc;\nuse std::fmt;\npub fn d() -> u8 { 4 }\npub fn e() {}\n",
            ),
        ],
    );
    assert_eq!(
        diff,
        "tests/it/eth/nodes.rs (added)\n  \
         > fn d  from tests/it/eth.rs  :3\n  \
         + fn e  pub fn e()\n  \
         + 2 use edges\n\
         tests/it/eth.rs -> tests/it/eth/wire.rs (renamed, 75% items kept)\n  \
         - use std::io\n  \
         + use super::helpers\n  \
         ~ fn c [body]  :5\n\
         # 2 files: 1 added, 0 removed, 1 changed, 1 moved items\n"
    );
}

#[test]
fn generated_items_are_named_like_written_items() {
    // Reduced from reth's crates/concurrency/src/sync/iter.rs.
    let written = "impl<T> IntoParallelIterator for Vec<T> {\n    type Item = T;\n}\n\
                   impl<'a, T> IntoParallelIterator for &'a Option<T> {\n    type Item = &'a T;\n}\n";
    let generated = "macro_rules! into_parallel {\n    ([$($generics:tt)*] $source:ty) => {\n        \
                     impl<$($generics)*> IntoParallelIterator for $source {\n            \
                     type Item = <$source as Tr>::Item;\n        }\n    };\n}\n\
                     into_parallel!([T] Vec<T>);\ninto_parallel!(['a, T] &'a Option<T>);\n";
    let new = outline::parse(generated.as_bytes()).unwrap();
    let names: Vec<String> = new.generated.iter().map(|it| it.qualified_name()).collect();
    assert_eq!(
        names,
        [
            "impl IntoParallelIterator for Vec<T>",
            "<Vec<T> as IntoParallelIterator>::Item",
            "impl IntoParallelIterator for &'a Option<T>",
            "<&'a Option<T> as IntoParallelIterator>::Item",
        ]
    );
    assert_eq!(
        new.generated[0].signature,
        "impl<T> IntoParallelIterator for Vec<T>"
    );
    // The impls keep their names, so only the associated types, whose values changed, differ.
    assert_eq!(
        changes(written, generated),
        [
            "+into_parallel",
            "+toplevel into_parallel!",
            "+toplevel into_parallel!",
            "~<Vec<T> as IntoParallelIterator>::Item s=true b=false a=false",
            "~<&'a Option<T> as IntoParallelIterator>::Item s=true b=false a=false",
        ]
    );
}

#[test]
fn match_arm_braces_from_rustfmt_are_not_a_change() {
    // reth crates/cli/util/src/parsers.rs, reformatted by rustfmt at max_width 60 with reth's
    // config: an arm that no longer fits is wrapped in a block and loses its comma.
    let one = "pub fn hash_or_num_value_parser(value: &str) -> eyre::Result<BlockHashOrNumber, eyre::Error> {\n    \
               match B256::from_str(value) {\n        \
               Ok(hash) => Ok(BlockHashOrNumber::Hash(hash)),\n        \
               Err(_) => Ok(BlockHashOrNumber::Number(value.parse()?)),\n    }\n}\n";
    let narrow = "pub fn hash_or_num_value_parser(\n    value: &str,\n) -> eyre::Result<BlockHashOrNumber, eyre::Error> {\n    \
                  match B256::from_str(value) {\n        \
                  Ok(hash) => Ok(BlockHashOrNumber::Hash(hash)),\n        \
                  Err(_) => {\n            Ok(BlockHashOrNumber::Number(value.parse()?))\n        }\n    }\n}\n";
    assert_eq!(changes(one, narrow), Vec::<String>::new());

    // A block with a statement, a label or a modifier is not the same as its tail.
    for block in [
        "{ g(); x }",
        "'a: { x }",
        "unsafe { x }",
        "async { x }",
        "{ #![allow(unused)] x }",
    ] {
        let before = "fn f(v: u8) -> u8 {\n    match v {\n        _ => x,\n    }\n}\n";
        let after = before.replace("_ => x,", &format!("_ => {block}"));
        assert_eq!(
            changes(before, &after),
            ["~f s=false b=true a=false"],
            "{block}"
        );
    }
}

#[test]
fn closure_braces_from_rustfmt_are_not_a_change() {
    // reth crates/cli/util/src/parsers.rs, reformatted by rustfmt at max_width 60 with reth's
    // config: a closure body that no longer fits is wrapped in a block.
    let one = "pub fn format_duration(duration: Duration) -> String {\n    \
               let span = SignedDuration::try_from(duration)\n        \
               .and_then(|span| span.round(SpanRound::new().largest(Unit::Day)));\n    \
               span\n}\n";
    let narrow = "pub fn format_duration(duration: Duration) -> String {\n    \
                  let span = SignedDuration::try_from(duration).and_then(|span| {\n        \
                  span.round(\n            SpanRound::new().largest(Unit::Day),\n        )\n    });\n    \
                  span\n}\n";
    assert_eq!(changes(one, narrow), Vec::<String>::new());

    // A block with a statement or a modifier is not the same as its tail.
    for body in ["{ g(); x }", "async { x }", "unsafe { x }"] {
        let before = "fn f() {\n    let c = |v| x;\n}\n";
        let after = before.replace("|v| x", &format!("|v| {body}"));
        assert_eq!(
            changes(before, &after),
            ["~f s=false b=true a=false"],
            "{body}"
        );
    }
}

#[test]
fn semicolon_after_a_final_return_is_not_a_change() {
    // stateless crates/zeth-mpt/src/mpt/rlp.rs and crates/tries/src/default.rs, reformatted by
    // rustfmt at max_width 60: rustfmt's `trailing_semicolon` adds `;` after a `return`,
    // `break` or `continue` that ends a block, and wraps the arm in a block.
    let one = "fn decode_path(v: u8) -> Result<u8, Error> {\n    \
               let Some(x) = get(v) else { continue };\n    \
               match v {\n        \
               0 => Ok(x),\n        \
               _ => return Err(Error::Custom(\"node is not an extension or leaf\")),\n    }\n}\n";
    let narrow = "fn decode_path(v: u8) -> Result<u8, Error> {\n    \
                  let Some(x) = get(v) else {\n        continue;\n    };\n    \
                  match v {\n        \
                  0 => Ok(x),\n        \
                  _ => {\n            return Err(Error::Custom(\n                \
                  \"node is not an extension or leaf\",\n            ));\n        }\n    }\n}\n";
    assert_eq!(changes(one, narrow), Vec::<String>::new());

    // Other semicolons are kept: `x;` discards the value of `x`, and a `return;` that is not
    // last is followed by more code.
    for (before, after) in [
        ("fn f() -> u8 { x }", "fn f() -> u8 { x; }"),
        ("fn f() { return; g() }", "fn f() { return g() }"),
        (
            "fn f() { if a { return } g() }",
            "fn f() { if a { return; g() } }",
        ),
    ] {
        assert_eq!(
            changes(before, after),
            ["~f s=false b=true a=false"],
            "{after}"
        );
    }
}

#[test]
fn unnamed_consts_are_compared() {
    // Reported by na-queries: `const _` has no name node, so it was not listed and every edit
    // to it, such as a static assertion, was lost.
    let before = "const _: () = { assert!(1 == 1); };\nconst _: () = assert!(N > 0);\n";
    let after = "const _: () = { assert!(2 == 3); };\nconst _: () = assert!(N > 0);\n";
    assert_eq!(changes(before, after), ["~_ s=false b=true a=false"]);
    assert_eq!(changes("", "const _: u8 = 0;\n"), ["+_"]);
    assert_eq!(changes("const _: u8 = 0;\n", ""), ["-_"]);
}

#[test]
fn impls_with_other_generic_arguments_pair_only_when_left_over() {
    // The loose pass pairs `impl Foo<A>` with `impl Foo<B>` only when neither has an exact
    // match left, and shows the old and new signature. This is how reth renames or drops a
    // type parameter (BatchSeed<'_, 'de>, TowerServiceNoHttp<RpcMiddleware> -> <S>), so it stays.
    let before = "impl Foo<A> {\n    fn x(&self) {}\n}\n";
    let after = "impl Foo<B> {\n    fn x(&self) {}\n}\n";
    assert_eq!(
        changes(before, after),
        ["~impl Foo<B> s=true b=false a=false"]
    );

    // When both impls stay, each pairs with itself, and an added one is an addition.
    let before = "impl Foo<A> {\n    fn x(&self) {}\n}\nimpl Foo<B> {\n    fn x(&self) { 1 }\n}\n";
    let after = format!("{before}impl Foo<C> {{\n    fn x(&self) {{}}\n}}\n");
    assert_eq!(changes(before, &after), ["+impl Foo<C>", "+Foo<C>::x"]);
    let after = before.replace("{ 1 }", "{ 2 }");
    assert_eq!(
        changes(before, &after),
        ["~Foo<B>::x s=false b=true a=false"]
    );
}

#[test]
fn an_elided_lifetime_in_an_impl_header_is_a_signature_change() {
    // clippy's `needless_lifetimes` fix, as in serde 8e1ae685: the impl and its items stay,
    // so only the impl header changes. The lifetimes are outside `<>`, after `&` and `+`.
    let before = "impl<'a> Expected for &'a str {\n    fn fmt(&self) {}\n}\n\
                  impl<'a> Display for Expected + 'a {\n    fn fmt(&self) {}\n}\n\
                  impl<'a, A> SeqAccess for &'a mut A {\n    fn next(&mut self) {}\n}\n";
    let after = "impl Expected for &str {\n    fn fmt(&self) {}\n}\n\
                 impl Display for Expected + '_ {\n    fn fmt(&self) {}\n}\n\
                 impl<A> SeqAccess for &mut A {\n    fn next(&mut self) {}\n}\n";
    assert_eq!(
        changes(before, after),
        [
            "~impl Expected for &str s=true b=false a=false",
            "~impl Display for Expected + '_ s=true b=false a=false",
            "~impl SeqAccess for &mut A s=true b=false a=false",
        ]
    );
    // A lifetime bound that is dropped, in a trait impl's container too.
    assert_eq!(
        changes(
            "impl<'a> Display for dyn Expected + 'a {\n    fn fmt(&self) {}\n}\n",
            "impl Display for dyn Expected {\n    fn fmt(&self) {}\n}\n"
        ),
        ["~impl Display for dyn Expected s=true b=false a=false"]
    );
    // A reference and its referent stay apart.
    assert_eq!(
        changes("impl Tr for &'a A {}\n", "impl Tr for A {}\n"),
        ["-impl Tr for &'a A", "+impl Tr for A"]
    );
}

#[test]
fn an_item_moved_to_another_container_of_the_same_path_is_a_change() {
    // Two impls of one type, `#[cfg]` variants of a module or trait, and extern blocks give
    // their items the same container path. An item moved from one to the other changes its
    // bounds, the cfg it is compiled under, or its ABI.
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "impl<T> Foo<T> {\n    fn a(&self) {}\n}\nimpl Foo<u8> {\n    fn c(&self) {}\n}\n",
            "impl<T> Foo<T> {\n}\nimpl Foo<u8> {\n    fn a(&self) {}\n    fn c(&self) {}\n}\n",
            &["-Foo<T>::a", "+Foo<u8>::a"],
        ),
        (
            "impl<T: Clone> Foo<T> {\n    fn a(&self) {}\n}\nimpl<T> Foo<T> {\n}\n",
            "impl<T: Clone> Foo<T> {\n}\nimpl<T> Foo<T> {\n    fn a(&self) {}\n}\n",
            &["-Foo<T>::a", "+Foo<T>::a"],
        ),
        (
            "impl Tr for Foo<u8> {\n    fn a(&self) {}\n}\nimpl Tr for Foo<u16> {}\n",
            "impl Tr for Foo<u8> {}\nimpl Tr for Foo<u16> {\n    fn a(&self) {}\n}\n",
            &["-<Foo<u8> as Tr>::a", "+<Foo<u16> as Tr>::a"],
        ),
        (
            "#[cfg(a)]\nmod m {\n    fn f() {}\n}\n#[cfg(not(a))]\nmod m {\n}\n",
            "#[cfg(a)]\nmod m {\n}\n#[cfg(not(a))]\nmod m {\n    fn f() {}\n}\n",
            &["-m::f", "+m::f"],
        ),
        (
            "#[cfg(a)]\ntrait T {\n    fn f() {}\n}\n#[cfg(not(a))]\ntrait T {\n}\n",
            "#[cfg(a)]\ntrait T {\n}\n#[cfg(not(a))]\ntrait T {\n    fn f() {}\n}\n",
            &["-T::f", "+T::f"],
        ),
        (
            "#[cfg(a)]\nmod m {\n    pub use x::Y;\n}\n#[cfg(not(a))]\nmod m {\n}\n",
            "#[cfg(a)]\nmod m {\n}\n#[cfg(not(a))]\nmod m {\n    pub use x::Y;\n}\n",
            &["-use x::Y", "+use x::Y"],
        ),
        (
            "extern \"C\" {\n    fn f();\n}\nextern \"system\" {\n    fn g();\n}\n",
            "extern \"C\" {\n}\nextern \"system\" {\n    fn f();\n    fn g();\n}\n",
            &["~f s=true b=false a=false"],
        ),
        (
            "mod m {\n    extern \"C\" {\n        fn f();\n    }\n    extern \"system\" {}\n}\n",
            "mod m {\n    extern \"C\" {}\n    extern \"system\" {\n        fn f();\n    }\n}\n",
            &["~m::f s=true b=false a=false"],
        ),
        (
            "#[link(name = \"a\")]\nextern \"C\" {\n    fn f();\n}\n\
             #[link(name = \"b\")]\nextern \"C\" {\n    fn g();\n}\n",
            "#[link(name = \"a\")]\nextern \"C\" {\n}\n\
             #[link(name = \"b\")]\nextern \"C\" {\n    fn f();\n    fn g();\n}\n",
            &["~f s=false b=false a=true"],
        ),
        (
            "extern \"C\" {\n    fn f();\n}\n",
            "unsafe extern \"C\" {\n    fn f();\n}\n",
            &[
                "-toplevel extern \"C\"",
                "+toplevel unsafe extern \"C\"",
                "~f s=true b=false a=false",
            ],
        ),
    ];
    for (before, after, want) in cases {
        assert_eq!(changes(before, after), *want, "{before}");
    }

    // A changed impl header still pairs the impls, and their items with each other.
    assert_eq!(
        changes(
            "impl<'a> S<'a> {\n    fn a(&self) {}\n}\n",
            "impl S {\n    fn a(&self) {}\n}\n"
        ),
        ["~impl S s=true b=false a=false"]
    );
    // Moving whole `#[cfg]` variants, or items inside one, is no change.
    let before = "#[cfg(a)]\nmod m {\n    fn f() {}\n    fn g() {}\n}\n#[cfg(not(a))]\nmod m {\n    fn f() {}\n}\n";
    let after = "#[cfg(not(a))]\nmod m {\n    fn f() {}\n}\n#[cfg(a)]\nmod m {\n    fn g() {}\n    fn f() {}\n}\n";
    assert_eq!(changes(before, after), Vec::<String>::new());
}

#[test]
fn optional_comma_after_a_block_arm_is_not_a_change() {
    // A comma after an arm whose body ends in a block is optional, and rustfmt removes it
    // (`match_block_trailing_comma = false`, the default) or adds it (`true`).
    for (before, after) in [
        ("A => {},", "A => {}"),
        ("A => { g(); },", "A => { g(); }"),
        ("A => if c { 1 } else { 2 },", "A => if c { 1 } else { 2 }"),
        ("A => match y { _ => 1 },", "A => match y { _ => 1 }"),
        ("A => unsafe { g() },", "A => unsafe { g() }"),
    ] {
        let wrap = |arm: &str| {
            format!("fn f() {{\n    match x {{\n        {arm}\n        B => 1,\n    }}\n}}\n")
        };
        assert_eq!(
            changes(&wrap(before), &wrap(after)),
            Vec::<String>::new(),
            "{before}"
        );
    }
}

#[test]
fn one_element_tuple_comma_after_an_arrow_in_a_token_tree_is_a_change() {
    // In a token tree `->` and `=>` are two tokens, `-` or `=` and `>`. A `>` before `(` was
    // taken as the end of a turbofish call, so `-> (u8,)` and `=> (x,)` lost their comma.
    for (before, after) in [
        (
            "macro_rules! m { () => { fn f() -> (u8) { g() } }; }\n",
            "macro_rules! m { () => { fn f() -> (u8,) { g() } }; }\n",
        ),
        (
            "fn m() { run!(|| -> (u8) { g() }); }\n",
            "fn m() { run!(|| -> (u8,) { g() }); }\n",
        ),
        (
            "fn m() { run!(match a { _ => (x) }); }\n",
            "fn m() { run!(match a { _ => (x,) }); }\n",
        ),
    ] {
        assert_eq!(
            changes(before, after),
            ["~m s=false b=true a=false"],
            "{after}"
        );
    }
    // A turbofish call is still a call: its trailing comma does not count.
    assert_eq!(
        changes(
            "fn m() { run!(f::<u8>(x)); }\n",
            "fn m() { run!(f::<u8>(x,)); }\n"
        ),
        Vec::<String>::new()
    );
}

#[test]
fn comma_before_a_comparison_in_a_token_tree_is_a_change() {
    // The comma before the `>` that closes a generic list is rustfmt's, but a `>` in a macro's
    // token tree is a plain token, as in a comparison: `a, > b` is not `a > b`.
    assert_eq!(
        changes("fn m() { cmp!(a > b); }\n", "fn m() { cmp!(a, > b); }\n"),
        ["~m s=false b=true a=false"]
    );
}

/// The names of the items that the calls of a file's own macros generate.
fn generated(src: &str) -> Vec<String> {
    outline::parse(src.as_bytes())
        .unwrap()
        .generated
        .iter()
        .map(|it| it.qualified_name())
        .collect()
}

#[test]
fn a_fragment_cut_short_does_not_select_a_later_rule() {
    // `$t:ty` stopped at the `[` of `&'static [u8]`, so the first rule did not match and the
    // second one generated `Other`, which rustc never defines.
    let src = "macro_rules! m {\n    ($n:ident: $t:ty) => { pub struct $n($t); };\n    \
               ($n:ident: $($r:tt)*) => { pub struct Other; };\n}\n\
               m!(A: &'static [u8]);\nm!(B: &mut [u8; 4]);\n";
    assert_eq!(generated(src), ["A", "B"]);
    let src = "macro_rules! enc { ($($t:ty),*) => { $(impl Enc for $t {})* }; }\n\
               enc!(u8, &[u8], Vec<u8>);\n";
    assert_eq!(
        generated(src),
        [
            "impl Enc for u8",
            "impl Enc for &[u8]",
            "impl Enc for Vec<u8>"
        ]
    );

    // `$e:expr` stopped at a comma inside closure parameters or a turbofish, so the call
    // matched the two-expression rule.
    let rules = "macro_rules! m {\n    ($e:expr) => { pub struct One; };\n    \
                 ($a:expr, $b:expr) => { pub struct Two; };\n}\n";
    for call in [
        "m!(|a, b| a);",
        "m!(move |a, b| a);",
        "m!(HashMap::<K, V>::new());",
        "m!(<HashMap<K, V> as Default>::default());",
    ] {
        assert_eq!(generated(&format!("{rules}{call}\n")), ["One"], "{call}");
    }
    assert_eq!(generated(&format!("{rules}m!(a, b);\n")), ["Two"]);
    // A `|` where an operand starts opens a closure, and after an operand it is an operator,
    // as rustc 1.98 reads them.
    assert_eq!(
        check_rules(rules, &["f = |a, b| a"], &["f = |a, b| a, c", "a | b, c"]),
        Vec::<String>::new()
    );
}

#[test]
fn generic_arguments_of_a_cast_or_a_qualified_path_do_not_end_an_expr_or_a_pat() {
    // After `as`, rustc parses a type, so a `<` there opens generic arguments, and so does a
    // `<` where an operand starts (a qualified path). The comma in them does not end
    // `$e:expr`: each call below defines `One`, as checked with rustc 1.98.
    let rules = "macro_rules! m {\n    ($e:expr) => { pub struct One; };\n    \
                 ($a:expr, $b:expr) => { pub struct Two; };\n}\n";
    let one = [
        "x as HashMap<K, V>",
        "&x as &dyn Tr<A, B>",
        "x as Result<u8, E>",
        "x as <T as Tr<A, B>>::Out",
        "x as foo::Bar<A, B>::Out",
        "x as *const Pair<A, B>",
        "x as fn(A, B) -> Pair<C, D>",
        "a + <HashMap<K, V>>::new()",
        "a * <T as Tr<A, B>>::f()",
        "!<T as Tr<A, B>>::C",
    ];
    // The type ends where rustc ends it, and these define `Two`.
    let two = [
        "x as u8 + y < z, w",
        "x as Vec<u8>, y",
        "x as u8, y",
        "x as u64 > y, z",
        "x as Box<T> << y, z",
        "f::<A>() < b, c > d",
        "a < b, c > d",
    ];
    assert_eq!(check_rules(rules, &one, &two), Vec::<String>::new());

    // The same in patterns, where a subpattern starts after `|`, `@`, `&` or `..=`. A `|`
    // ends a `pat` before edition 2021 and a range pattern is not read, so those calls are
    // not expanded.
    let rules = "macro_rules! m {\n    ($p:pat) => { pub struct One; };\n    \
                 ($a:pat, $b:pat) => { pub struct Two; };\n}\n";
    let one = [
        "A | <T as Tr<A, B>>::C",
        "x @ <T as Tr<A, B>>::C",
        "&<T as Tr<A, B>>::C",
        "0..=<T as Tr<A, B>>::MAX",
        "<HashMap<K, V>>::C | A",
    ];
    let two = ["A, B", "A | <T>::C, B"];
    assert_eq!(
        check_rules(rules, &one, &two),
        [
            "A | <T as Tr<A, B>>::C",
            "0..=<T as Tr<A, B>>::MAX",
            "<HashMap<K, V>>::C | A",
            "A | <T>::C, B"
        ]
    );
}

/// Expands `m!(call)` for each call under `rules`, which define `One` for one fragment and
/// `Two` for two. Each call in `one` must define `One`, as with rustc, or nothing, and each in
/// `two` `Two` or nothing: a call is not expanded where the expander cannot tell for certain
/// where a fragment ends. Returns the calls that are not expanded.
fn check_rules(rules: &str, one: &[&str], two: &[&str]) -> Vec<String> {
    let mut declined = Vec::new();
    for (calls, want) in [(one, "One"), (two, "Two")] {
        for call in calls {
            let got = generated(&format!("{rules}m!({call});\n"));
            if got.is_empty() {
                declined.push(call.to_string());
            } else {
                assert_eq!(got, [want], "m!({call})");
            }
        }
    }
    declined
}

/// Expands `m!(call)` for each case under `rules`, whose first rule defines `One` and whose
/// second defines `Two`, and checks the rule taken, or `None` for a call that is not expanded.
fn check_outcomes(rules: &str, cases: &[(&str, Option<&str>)]) {
    for (call, want) in cases {
        assert_eq!(
            generated(&format!("{rules}m!({call});\n")),
            want.iter().copied().collect::<Vec<_>>(),
            "m!({call})"
        );
    }
}

/// Calls and the rule each takes, or `None` for a call that is not expanded.
type Outcomes<'a> = &'a [(&'a str, Option<&'a str>)];

/// Rules whose first takes one `frag` fragment for the whole call, and whose second takes any
/// call of two or more token trees.
fn one_fragment_or_more_tokens(frag: &str) -> String {
    format!(
        "macro_rules! m {{\n    ($x:{frag}) => {{ pub struct One; }};\n    \
         ($a:tt $($r:tt)+) => {{ pub struct Two; }};\n}}\n"
    )
}

#[test]
fn a_fragment_ends_where_rustc_ends_it_or_the_call_is_not_expanded() {
    // rustc ends a fragment at the first token that cannot go on with it, such as a name after
    // a whole expression, type or pattern. The fragment then does not take the whole call, so
    // the first rule fails and rustc takes the second. Each outcome below is the one rustc 1.98
    // gives in editions 2015, 2018, 2021 and 2024.
    let cases: &[(&str, Outcomes)] = &[
        (
            "expr",
            &[
                ("a b", Some("Two")),
                ("a + b c", Some("Two")),
                ("f(x) y", Some("Two")),
                ("a + b", Some("One")),
            ],
        ),
        (
            "ty",
            &[
                ("u8 u16", Some("Two")),
                ("Vec<u8> x", Some("Two")),
                ("u8 - 1", Some("Two")),
                ("Vec<u8>", Some("One")),
            ],
        ),
        (
            "pat",
            &[
                ("a b", Some("Two")),
                ("Some(x) y", Some("Two")),
                ("Some(x)", Some("One")),
            ],
        ),
        (
            "stmt",
            &[
                ("a b", Some("Two")),
                ("let x = a b", Some("Two")),
                ("let x = a + b", Some("One")),
            ],
        ),
    ];
    for (frag, cases) in cases {
        check_outcomes(&one_fragment_or_more_tokens(frag), cases);
    }

    // A fragment that rustc does not start at the first token does not match there, and a
    // `path` is not a type: it takes neither `&` nor `+`.
    let any = |frag: &str| {
        format!(
            "macro_rules! m {{\n    ($x:{frag}) => {{ pub struct One; }};\n    \
             ($($t:tt)*) => {{ pub struct Two; }};\n}}\n"
        )
    };
    check_outcomes(
        &any("expr"),
        &[
            ("struct", Some("Two")),
            ("+ y", Some("Two")),
            ("=> y", Some("Two")),
        ],
    );
    check_outcomes(
        &any("path"),
        &[
            ("&a", Some("Two")),
            ("a + b", Some("Two")),
            ("a::b<C>", Some("One")),
        ],
    );

    // Where the editions differ (`_` and `const { 1 }` start an `expr` only in 2024, a `pat`
    // takes `A | B` from 2021, `gen` is a keyword from 2024), or where the end depends on how
    // rustc nests operators around a range, the call is not expanded.
    check_outcomes(
        &any("expr"),
        &[
            ("_", None),
            ("const { 1 }", None),
            ("..b = y", None),
            ("a..b = y", None),
        ],
    );
    check_outcomes(&any("pat"), &[("A | B", None)]);
    check_outcomes(&any("ty"), &[("gen", None)]);

    // The shape of real calls in hex 0.4 and oxc_index 5.0: each number is one `expr`.
    let src = "macro_rules! m { ($($n:expr)+) => { $(impl Foo for [u8; $n] {})+ }; }\n\
               m!(1 2 3);\n";
    assert_eq!(
        generated(src),
        [
            "impl Foo for [u8; 1]",
            "impl Foo for [u8; 2]",
            "impl Foo for [u8; 3]"
        ]
    );
}

#[test]
fn the_return_type_of_a_closure_does_not_end_an_expr() {
    // A closure with a return type has a type after `->`, then a block, so a `<` there opens
    // generic arguments. Each rule below is the one rustc 1.98 takes. An `async` closure is
    // not expanded, since `async` is a name before edition 2018.
    let rules = "macro_rules! m {\n    ($e:expr) => { pub struct One; };\n    \
                 ($a:expr, $b:expr) => { pub struct Two; };\n}\n";
    let one = [
        "|x| -> Pair<A, B> { x }",
        "move |x| -> Pair<A, B> { x }",
        "|| -> Result<(), E> { Ok(()) }",
        "async move || -> Pair<A, B> { x }",
        "|x| -> fn(A, B) -> Pair<C, D> { x }",
        "|x| -> &dyn Tr<A, B> { x }",
        "|x| -> <T as Tr<A, B>>::Out { x }",
        "|x| -> Pair<A, Pair<B, C>> { x }",
        "move |x| -> Box<dyn Fn(A, B) -> Pair<C, D>> { x }",
        "f = || -> Pair<A, B> { x }",
        "a .. || -> Pair<A, B> { x }",
        "|| -> Pair<A, B> { x } < y",
    ];
    let two = [
        "|x| -> Pair<A, B> { x }, y",
        "f = || -> Pair<A, B> { x }, y",
        "|x| -> Vec<u8> { x }, y",
        "|| -> u8 { x } < y, z",
    ];
    assert_eq!(
        check_rules(rules, &one, &two),
        ["async move || -> Pair<A, B> { x }"]
    );
}

#[test]
fn a_qualified_path_after_a_mut_borrow_a_raw_borrow_or_a_label_does_not_end_an_expr() {
    // An operand still starts after `&mut`, `&raw const`, `&raw mut` and `break 'a`, so a `<`
    // there opens a qualified path. Each rule below is the one rustc 1.98 takes. A `break`
    // is not read, so that call is not expanded.
    let rules = "macro_rules! m {\n    ($e:expr) => { pub struct One; };\n    \
                 ($a:expr, $b:expr) => { pub struct Two; };\n}\n";
    let one = [
        "&mut <HashMap<K, V>>::new()",
        "&mut <T as Tr<A, B>>::C",
        "&&mut <T as Tr<A, B>>::C",
        "& mut <T as Tr<A, B>>::C",
        "&raw const <T as Tr<A, B>>::C",
        "&raw mut <T as Tr<A, B>>::C",
        "break 'a <T as Tr<A, B>>::C",
        "a = &mut <V<A, B>>::f()",
        "x as u8 == &mut <T as Tr<A, B>>::C",
    ];
    let two = ["&raw < y, z", "&raw, z", "&mut raw < y, z", "&mut x < y, z"];
    assert_eq!(
        check_rules(rules, &one, &two),
        ["break 'a <T as Tr<A, B>>::C"]
    );
}

#[test]
fn a_stmt_fragment_reads_let_types_and_items_as_rustc_does() {
    // A `stmt` is a `let`, whose type after `:` has generic arguments, an item, whose
    // generics and `;` belong to it, or an expression. Each rule below is the one rustc 1.98
    // takes. A statement with an attribute, an item or one that starts with a keyword or a
    // block is not read, so those calls are not expanded.
    let rules = "macro_rules! m {\n    ($s:stmt) => { pub struct One; };\n    \
                 ($a:stmt, $b:stmt) => { pub struct Two; };\n}\n";
    let one = [
        "let x: HashMap<K, V> = y",
        "let x: HashMap<K, V>",
        "let x: fn(A, B) -> Pair<C, D> = y",
        "let x: &dyn Tr<A, B> = y",
        "let x: <T as Tr<A, B>>::Out = y",
        "let x: Pair<A, B> = y else { return }",
        "let x: Pair<A, B> = y as Pair<C, D>",
        "#[cfg(x)] let x: Pair<A, B> = y",
        "let Foo::<A, B> { x, y } = z",
        "fn f<A, B>() {}",
        "pub fn f<A, B>() {}",
        "#[cfg(x)] fn f<A, B>() {}",
        "fn f() -> Pair<A, B> {}",
        "fn f() where A: Tr<B, C> {}",
        "const fn f<A, B>() {}",
        "async fn f<A, B>() {}",
        "unsafe fn f<A, B>() {}",
        "extern \"C\" fn f<A, B>() {}",
        "trait T<A, B> {}",
        "trait T: Tr<A, B> {}",
        "enum E<A, B> { X }",
        "union U<A, B> { a: A }",
        "impl<A, B> Tr for S<A, B> {}",
        "struct S<A, B>(A, B);",
        "struct S;",
        "type X = Pair<A, B>;",
        "type X<A, B> where A: Tr = Pair<A, B>;",
        "const C: Pair<A, B> = x;",
        "const C: u8 = a < b;",
        "static C: u8 = a < b;",
        "use a::{b, c};",
        "extern crate a;",
        "mod q {}",
        "x = Pair::<A, B>::new()",
        "const { a < b }",
    ];
    let two = [
        "let x: u8 = y, z",
        "let x: u8, z",
        "let x: Vec<u8> = y, z",
        "let x: u8 = a < b, c > d",
        "let x: Pair<A, B> = y < z, w",
        "let x: Pair<A, B>, y",
        "fn f<A, B>() {}, x",
        "impl<A, B> Tr for S<A, B> {}, x",
        "x < y, z",
        "unsafe { a < b }, c",
    ];
    assert_eq!(
        check_rules(rules, &one, &two),
        [
            "#[cfg(x)] let x: Pair<A, B> = y",
            "fn f<A, B>() {}",
            "pub fn f<A, B>() {}",
            "#[cfg(x)] fn f<A, B>() {}",
            "fn f() -> Pair<A, B> {}",
            "fn f() where A: Tr<B, C> {}",
            "const fn f<A, B>() {}",
            "async fn f<A, B>() {}",
            "unsafe fn f<A, B>() {}",
            "extern \"C\" fn f<A, B>() {}",
            "trait T<A, B> {}",
            "trait T: Tr<A, B> {}",
            "enum E<A, B> { X }",
            "union U<A, B> { a: A }",
            "impl<A, B> Tr for S<A, B> {}",
            "struct S<A, B>(A, B);",
            "struct S;",
            "type X = Pair<A, B>;",
            "type X<A, B> where A: Tr = Pair<A, B>;",
            "const C: Pair<A, B> = x;",
            "const C: u8 = a < b;",
            "static C: u8 = a < b;",
            "use a::{b, c};",
            "extern crate a;",
            "mod q {}",
            "const { a < b }",
            "fn f<A, B>() {}, x",
            "impl<A, B> Tr for S<A, B> {}, x",
            "unsafe { a < b }, c"
        ]
    );
}

#[test]
fn the_type_after_as_ends_at_an_operator_after_a_whole_type() {
    // After a whole type, such as `u8`, `[u8; 4]` or `Pair<A, B>`, a `&`, `&&`, `*` or `!` is
    // an operator, not the start of a reference, pointer or never type, so a `<` after the
    // next operand is a comparison. Each rule below is the one rustc 1.98 takes.
    let rules = "macro_rules! m {\n    ($e:expr) => { pub struct One; };\n    \
                 ($a:expr, $b:expr) => { pub struct Two; };\n}\n";
    let one = [
        "x as &dyn Tr<A, B>",
        "x as *const Pair<A, B>",
        "x as &'a mut Pair<A, B>",
        "x as unsafe extern \"C\" fn(A, B) -> Pair<C, D>",
        "x as for<'a> fn(&'a u8) -> Pair<A, B>",
        "x as &dyn for<'a> Fn(&'a u8) -> Pair<A, B>",
        "x as <T as Tr<A, B>>::Out",
        "x as foo::Bar<A, B>::Out",
        "x as u8 & y as Pair<A, B>",
    ];
    let two = [
        "x as u8 & y < z, w",
        "x as usize & mask < limit, y",
        "x as u8 & !y < z, w",
        "x as [u8; 4] && y << z, w",
        "x as (A, B) & y < z, w",
        "x as u8 * y < z, w",
        "x as Pair<A, B> & y < z, w",
        "x as u8 && b < c, d",
        "x as ! & y < z, w",
        "x as ! < z, w",
        "*x as ! < *z, w",
        "x as _ & y < z, w",
        "x as Self & y < z, w",
        "x as fn() -> u8 & y < z, w",
        "x as u8 >> y < z, w",
        "x as Box<T> < y, z",
        "x as Vec<u8> << y, z",
    ];
    assert_eq!(check_rules(rules, &one, &two), Vec::<String>::new());
}

#[test]
fn a_macro_is_expanded_only_in_its_textual_scope() {
    // `m` is defined in `mod Foo` and is not visible in `impl Foo`, which only shares the name.
    let src = "mod Foo {\n    macro_rules! m { () => { fn invented() {} }; }\n}\n\
               struct Foo;\nimpl Foo {\n    m!();\n}\n";
    assert_eq!(generated(src), Vec::<String>::new());
    // Nor in a second module of the same name, as with `#[cfg]` alternatives.
    let src = "#[cfg(a)]\nmod x {\n    macro_rules! m { () => { fn invented() {} }; }\n}\n\
               #[cfg(not(a))]\nmod x {\n    m!();\n}\n";
    assert_eq!(generated(src), Vec::<String>::new());
    // It is visible in the module it is defined in, in impls there and in nested modules.
    let src = "mod x {\n    macro_rules! m { ($n:ident) => { fn $n() {} }; }\n    m!(a);\n    \
               impl Foo {\n        m!(b);\n    }\n    mod y {\n        m!(c);\n    }\n}\n";
    assert_eq!(generated(src), ["x::a", "x::Foo::b", "x::y::c"]);
}

#[test]
#[ignore = "known limit: a trailing comma in macro arguments is not hashed, see docs/design.md"]
fn trailing_comma_in_macro_arguments_that_the_macro_distinguishes_is_a_change() {
    // rustfmt adds a trailing comma when it lays out macro arguments vertically, so the hash
    // leaves it out. A macro whose rules tell `(x)` from `(x,)` then hides the edit.
    let before = "macro_rules! m { ($a:expr) => { 1 }; ($a:expr,) => { 2 }; }\n\
                  fn f() -> u8 { m!(x) }\n";
    let after = before.replace("m!(x)", "m!(x,)");
    assert_eq!(changes(before, &after), ["~f s=false b=true a=false"]);
}

#[test]
fn visibility_and_attribute_changes_of_a_use_are_changes() {
    // `use` to `pub use` adds a re-export, and a `#[cfg]` on a `use` makes it conditional.
    // The edges keep their paths, so only the visibility and the attributes tell.
    let before = "mod a;\n\
                  use a::B;\n\
                  #[cfg(test)]\n\
                  use a::C;\n\
                  use a::{D, E};\n\
                  #[doc(inline)]\n\
                  pub use a::G;\n\
                  mod m {\n    use super::a::H;\n}\n";
    let after = "mod a;\n\
                 pub use a::B;\n\
                 use a::C;\n\
                 #[cfg(feature = \"x\")]\n\
                 pub(crate) use a::{E, D};\n\
                 #[doc(inline)]\n\
                 pub use a::{G, I};\n\
                 mod m {\n    pub use super::a::H;\n}\n";
    let diff = cli_diff(&[("src/lib.rs", before)], &[("src/lib.rs", after)]);
    assert_eq!(
        diff,
        "src/lib.rs (modified)\n  \
         + use a::I\n  \
         ~ use a::B [signature]  `use a::B` -> `pub use a::B`  :2\n  \
         ~ use a::C [attrs]  :3\n  \
         ~ use a::D [signature, attrs]  `use a::D` -> `pub(crate) use a::D`  :5\n  \
         ~ use a::E [signature, attrs]  `use a::E` -> `pub(crate) use a::E`  :5\n  \
         ~ use super::a::H  (in m) [signature]  `use super::a::H` -> `pub use super::a::H`  :9\n\
         # 1 files: 0 added, 0 removed, 0 changed items\n"
    );
    let json = cli_run(
        &[("src/lib.rs", before)],
        &[("src/lib.rs", after)],
        &["--format", "json", "item-diff", "HEAD~1", "HEAD"],
    );
    assert!(
        json.contains(concat!(
            r#"{"op":"~","kind":"use","path":"a::D","alias":null,"glob":false,"container":[],"#,
            r#""line":5,"vis":"pub(crate)","old_vis":"","changed":["signature","attrs"]}"#
        )),
        "{json}"
    );

    // Order and layout inside a use tree are not changes.
    let diff = cli_diff(
        &[("src/lib.rs", "#[cfg(x)]\npub use a::{B, C};\n")],
        &[(
            "src/lib.rs",
            "#[cfg(x)]\npub use a::{\n    C,\n    B,\n};\n",
        )],
    );
    assert_eq!(diff, "# 0 files: 0 added, 0 removed, 0 changed items\n");
}

#[test]
fn items_named_gen_in_edition_2021_code_are_compared() {
    // `gen` is a keyword from edition 2024 on. Edition 2021 code names items `gen`, as syn
    // 2.0.87 does with its `mod gen { pub mod fold; .. }` and rand 0.8 with `Rng::gen`.
    let before = "mod gen {\n    pub mod fold;\n}\n\
                  pub trait Rng {\n    fn gen<T>(&mut self) -> T;\n}\n\
                  pub fn gen() -> u8 {\n    1\n}\n";
    let after = "mod gen {\n    pub mod visit;\n}\n\
                 pub trait Rng {\n    fn gen<T>(&self) -> T;\n}\n";
    let names: Vec<String> = outline::parse(before.as_bytes())
        .unwrap()
        .items
        .iter()
        .map(|it| it.qualified_name())
        .collect();
    assert_eq!(names, ["gen", "gen::fold", "Rng", "Rng::gen", "gen"]);
    assert_eq!(
        changes(before, after),
        [
            "-gen::fold",
            "-gen",
            "+gen::visit",
            "~Rng::gen s=true b=false a=false"
        ]
    );
}

#[test]
fn json_output_with_moves_is_version_2() {
    // A version 1 consumer reads a moved item as a `-` in the old file and a `+` in the new
    // one. Moves now give one `>` entry and drop the `-`, so the version changes.
    let out = cli_run(
        &[
            ("src/a.rs", "pub fn keep() {}\npub fn moved() -> u8 { 1 }\n"),
            ("src/b.rs", "pub fn other() {}\n"),
        ],
        &[
            ("src/a.rs", "pub fn keep() {}\n"),
            (
                "src/b.rs",
                "pub fn other() {}\npub fn moved() -> u8 { 1 }\n",
            ),
        ],
        &["--format", "json", "item-diff", "HEAD~1", "HEAD"],
    );
    assert!(
        out.starts_with(r#"{"version":2,"command":"item-diff","#),
        "{out}"
    );
    assert!(
        out.contains(concat!(
            r#"{"op":">","kind":"fn","name":"moved","qualified_name":"moved","container":[],"#,
            r#""from":"src/a.rs","old_qualified_name":"moved","signature":"pub fn moved() -> u8","#,
            r#""old_signature":"pub fn moved() -> u8","line":2,"old_line":2,"generated":false,"changed":[]}"#
        )),
        "{out}"
    );
    assert!(
        out.contains(r#""totals":{"files":1,"added":0,"removed":0,"changed":0,"moved":1}"#),
        "{out}"
    );
}

#[test]
fn function_bodies_do_not_expand_macros_or_define_them_for_the_module() {
    // Found when merging na-queries, which walks function bodies for `defs`, with na-itemdiff,
    // which expands calls of local macros. Items inside a body are not listed: the function's
    // body hash covers them. A call inside a body must not add generated items.
    let rules = "macro_rules! m { ($n:ident) => { pub struct $n; }; }\n";
    assert_eq!(
        generated(&format!("{rules}fn f() {{ m!(Local); }}\n")),
        Vec::<String>::new()
    );
    assert_eq!(
        changes(
            &format!("{rules}fn f() {{}}\n"),
            &format!("{rules}fn f() {{ m!(Local); }}\n")
        ),
        ["~f s=false b=true a=false"]
    );
    // A `macro_rules!` defined in a body is in scope only in that body, so a later call in the
    // module does not expand with it.
    let src = "fn f() {\n    macro_rules! m { () => { pub struct Leak; }; }\n}\nm!();\n";
    assert_eq!(generated(src), Vec::<String>::new());
    // A `const _` inside a body is not an item, and `defs` has no use for a definition named
    // `_`; the items in its body are still recorded.
    let o = outline::parse(b"fn f() { const _: () = { struct In; }; }\n").unwrap();
    let defs: Vec<String> = o
        .defs
        .iter()
        .map(|d| format!("{}::{}", d.container.join("::"), d.name))
        .collect();
    assert_eq!(defs, ["f::_::In"]);
}

/// The macro matcher recurses once per step of a repetition, so a long call of a local
/// `macro_rules!` overflowed the stack within the step budget and aborted the whole run: any
/// command on such a repository died with "has overflowed its stack". A call of 6000 token
/// trees takes about 18000 of the 20000 steps.
#[test]
fn a_long_call_of_a_local_macro_does_not_overflow_the_stack() {
    let mac = "macro_rules! items { ($($t:tt)*) => { $($t)* }; }\n";
    let fns: String = (0..1500).map(|i| format!("fn a{i}() {{}} ")).collect();
    let after = format!("{mac}items! {{ {fns}}}\n");
    let out = cli_diff(&[("src/lib.rs", mac)], &[("src/lib.rs", &after)]);
    assert!(
        out.contains("  + fn a1499  fn a1499()  (from a macro call)\n"),
        "{}",
        &out[..out.len().min(500)]
    );
    assert!(out.ends_with("# 1 files: 1501 added, 0 removed, 0 changed items\n"));
}

/// When a rule fails after a long repetition, the matcher backs off one iteration at a time,
/// and at each step it copied the bindings of every iteration so far: time quadratic in the
/// call, which the step budget does not bound. A 1 MB file of 200 such calls of 5000 tokens
/// took 48 s to index in a release build. Each call here fails the first rule at its end and
/// expands by the second.
#[test]
fn a_rule_that_fails_after_a_long_repetition_takes_linear_time() {
    let calls = 100;
    let toks: String = (0..2500).map(|i| format!("a{i} ")).collect();
    let mut text = String::from(
        "macro_rules! m { ($($t:tt)* ;) => { fn x() {} }; ($($t:tt)*) => { fn y() {} }; }\n",
    );
    for _ in 0..calls {
        text += &format!("m! {{ {toks}}}\n");
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(outline::parse(text.as_bytes()).unwrap()).unwrap());
    let o = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the outline took over 20 s");
    let names: Vec<&str> = o.generated.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(names, vec!["y"; calls]);
}

#[test]
fn a_vis_fragment_takes_only_the_restrictions_rustc_takes() {
    // `pub(crate)`, `pub(self)`, `pub(super)` and `pub(in path)` are restricted. rustc reads any
    // other group after `pub`, such as the `(crate::A)` of a tuple struct field, as the next
    // token tree. Each rule below is the one rustc 1.98 takes in editions 2015 to 2024.
    let rules = "macro_rules! m {\n    ($v:vis ($($t:tt)*)) => { pub struct One; };\n    \
                 ($($t:tt)*) => { pub struct Two; };\n}\n";
    let one = [
        "pub (crate::A)",
        "pub (self::A)",
        "pub (crate, x)",
        "pub (A, B)",
        "pub ()",
        "pub(crate) (crate::A)",
    ];
    let two = ["pub (crate)", "pub (self)", "pub (super)", "pub (in a)"];
    assert_eq!(check_rules(rules, &one, &two), Vec::<String>::new());
    let rules = "macro_rules! m {\n    ($v:vis struct $n:ident) => { pub struct One; };\n    \
                 ($($t:tt)*) => { pub struct Two; };\n}\n";
    assert_eq!(
        check_rules(
            rules,
            &["pub(in a::b) struct S", "pub(crate) struct S"],
            &["pub(crate::a) struct S"]
        ),
        Vec::<String>::new()
    );
}

#[test]
fn a_call_with_a_c_string_is_not_expanded() {
    // From edition 2021, `c"s"` is one literal; before, it is the name `c` and a string. With
    // rustc 1.98 each call below takes `Two` in editions 2015 and 2018 and `One` in 2021 and
    // 2024. The edition is unknown, so none is expanded.
    for (rule, call) in [
        ("$x:tt", "c\"s\""),
        ("$x:literal", "c\"s\""),
        ("[$x:tt]", "[c\"s\"]"),
    ] {
        let src = format!(
            "macro_rules! m {{\n    ({rule}) => {{ pub struct One; }};\n    \
             ($($t:tt)*) => {{ pub struct Two; }};\n}}\nm!({call});\n"
        );
        assert_eq!(generated(&src), Vec::<String>::new(), "m!({call})");
    }
}

#[test]
fn local_macro_calls_take_the_rule_rustc_takes_in_every_edition() {
    // Each call in the corpus was compiled with rustc 1.98 in editions 2015, 2018, 2021 and
    // 2024. The expander does not know the edition, so a call it expands must define what rustc
    // defines in each edition where the call compiles. A call it does not expand is safe.
    let corpus = include_str!("data/macro_rules_oracle.txt");
    let mut rules = std::collections::BTreeMap::new();
    let (mut expanded, mut declined) = (0, 0);
    let mut wrong = Vec::new();
    for line in corpus.lines().filter(|l| !l.starts_with('#')) {
        let fields: Vec<&str> = line.split('\t').collect();
        if let ["rules", family, one, two] = fields.as_slice() {
            rules.insert(
                *family,
                format!("macro_rules! m {{\n    {one}\n    {two}\n}}\n"),
            );
            continue;
        }
        let [family, decisions, call] = fields.as_slice() else {
            panic!("bad line {line:?}");
        };
        let got = generated(&format!("{}m!({call});\n", rules[family]));
        match got.as_slice() {
            [] => declined += 1,
            [rule] => {
                expanded += 1;
                if decisions
                    .split(' ')
                    .any(|d| d != "invalid" && d != rule.as_str())
                {
                    wrong.push(format!("{family} m!({call}): {rule}, rustc {decisions}"));
                }
            }
            _ => wrong.push(format!("{family} m!({call}): {got:?}")),
        }
    }
    assert_eq!(wrong, Vec::<String>::new());
    assert_eq!((expanded, declined), (7250, 1600));
}

#[test]
fn a_unicode_name_that_is_not_alphanumeric_is_a_name() {
    // rustc reads names by the Unicode classes XID_Start and XID_Continue. `℘` and `℮` start
    // a name and are not alphabetic; `·`, `‿` and a combining mark continue one and are not
    // alphanumeric. With rustc 1.98 each call below takes `One` in editions 2015 to 2024.
    for (frag, calls) in [
        ("ident", &["℘", "℮", "_℘", "a·b", "a‿b", "x\u{303}"][..]),
        ("path", &["℘", "a::℘", "a·b::c"][..]),
        ("pat", &["℘", "a·b"][..]),
        ("pat_param", &["℘"][..]),
    ] {
        let rules = format!(
            "macro_rules! m {{\n    ($x:{frag}) => {{ pub struct One; }};\n    \
             ($($t:tt)*) => {{ pub struct Two; }};\n}}\n"
        );
        for call in calls {
            assert_eq!(
                generated(&format!("{rules}m!({call});\n")),
                ["One"],
                "${frag} m!({call})"
            );
        }
    }
}

#[test]
fn a_doc_comment_in_a_call_matches_as_the_attribute_rustc_reads() {
    // rustc reads a doc comment in a macro call as `#[doc = ".."]`, two token trees, or
    // `#![doc = ".."]`, three, and skips a doc comment in a matcher. With rustc 1.98 each
    // call below takes `One` in editions 2015 to 2024.
    for (rule, call) in [
        ("$a:tt $b:tt", "/** x */"),
        ("$a:tt $b:tt", "/// x\n"),
        ("# ! [$($a:tt)*]", "//! x\n"),
        ("#[doc = $d:literal] $i:ident", "/// x\ny"),
        ("/// doc\n $a:ident", "x"),
    ] {
        let src = format!(
            "macro_rules! m {{\n    ({rule}) => {{ pub struct One; }};\n    \
             ($($t:tt)*) => {{ pub struct Two; }};\n}}\nm!({call});\n"
        );
        assert_eq!(generated(&src), ["One"], "({rule}) m!({call})");
    }
    // A doc comment passed on keeps its text, so the item keeps the hashes of a written one.
    let src = "macro_rules! m { ($($t:tt)*) => { $($t)* }; }\n\
               m!(/// a \"doc\"\n/** b */\npub struct S;);\n";
    let written = "/// a \"doc\"\n/** b */\npub struct S;\n";
    let (g, w) = (
        outline::parse(src.as_bytes()).unwrap(),
        outline::parse(written.as_bytes()).unwrap(),
    );
    assert_eq!(g.generated.len(), 1);
    assert_eq!(g.generated[0].attr_hash, w.items[0].attr_hash);
    assert_eq!(g.generated[0].body_hash, w.items[0].body_hash);
}

#[test]
fn a_call_with_a_token_that_the_editions_lex_apart_is_not_expanded() {
    // From edition 2021, `'r#a` is one raw lifetime; before, it is `'r`, `#` and `a`. Before
    // edition 2021, `k#fn` is `k`, `#` and `fn`; after, rustc rejects it. With rustc 1.98 each
    // call below takes `Two` in editions 2015 and 2018, and `One` in 2021 and 2024 or does not
    // compile there. The edition is unknown, so none is expanded.
    for (rule, call) in [
        ("$x:lifetime", "'r#a"),
        ("$x:tt", "'r#fn"),
        ("[$x:tt]", "['r#a]"),
        ("$x:tt", "k#fn"),
        ("$x:tt", "k#a"),
        ("$x:ident", "k#a"),
    ] {
        let src = format!(
            "macro_rules! m {{\n    ({rule}) => {{ pub struct One; }};\n    \
             ($($t:tt)*) => {{ pub struct Two; }};\n}}\nm!({call});\n"
        );
        assert_eq!(generated(&src), Vec::<String>::new(), "({rule}) m!({call})");
    }
}

#[test]
fn a_left_arrow_in_a_call_is_one_token_tree() {
    // rustc glues `<-` into one token, and splits it again where generic arguments open, as in
    // `Foo<-1>`. With rustc 1.98 each call below takes `One` in editions 2015 to 2024.
    for (rule, call) in [
        ("$a:tt", "<-"),
        ("$a:tt $b:tt", "x <-"),
        ("$t:ty", "Foo<-1>"),
        ("$t:ty", "Foo<-1, 2>"),
        ("$e:expr", "Foo::<-1>"),
        ("$p:pat", "Foo::<-1>"),
    ] {
        let src = format!(
            "macro_rules! m {{\n    ({rule}) => {{ pub struct One; }};\n    \
             ($($t:tt)*) => {{ pub struct Two; }};\n}}\nm!({call});\n"
        );
        assert_eq!(generated(&src), ["One"], "({rule}) m!({call})");
    }
}

#[test]
fn a_macro_use_module_extends_the_scope_of_its_macros() {
    // `#[macro_use]` on a module keeps the macros defined in it in scope after it, so they
    // shadow an earlier macro of the same name. rustc 1.98 defines `B` and `C` here.
    let src = "macro_rules! m { () => { pub struct A; } }\n\
               #[macro_use]\nmod inner { macro_rules! m { () => { pub struct B; } } }\n\
               m!();\n\
               pub mod a {\n    #[macro_use]\n    mod b { macro_rules! k { () => { pub struct C; } } }\n    \
               k!();\n}\n";
    assert_eq!(generated(src), ["B", "a::C"]);
    // A module in another file may define a macro of the same name: with `macro_rules! j { ..
    // pub struct E; }` in `x.rs`, rustc defines `E`. The call is not expanded.
    let src = "macro_rules! j { () => { pub struct D; } }\n#[macro_use]\nmod x;\nj!();\n";
    assert_eq!(generated(src), Vec::<String>::new());
}

#[test]
fn a_name_in_a_matcher_is_compared_as_rustc_compares_names() {
    // rustc compares names in Unicode normal form C, so `e` with a combining acute accent is
    // the name `é` and the first rule matches: rustc 1.98 defines `One` in editions 2015 to
    // 2024. The expander does not normalize names, so it does not expand the call.
    let src = "macro_rules! m {\n    (\u{e9}) => { pub struct One; };\n    \
               ($($t:tt)*) => { pub struct Two; };\n}\nm!(e\u{301});\n";
    assert_eq!(generated(src), Vec::<String>::new());
    // The same holds for the name of a lifetime.
    let src = "macro_rules! m {\n    ('\u{e9}) => { pub struct One; };\n    \
               ($($t:tt)*) => { pub struct Two; };\n}\nm!('e\u{301});\n";
    assert_eq!(generated(src), Vec::<String>::new());
    // The same name in the same form matches.
    let src = "macro_rules! m {\n    (\u{e9}) => { pub struct One; };\n    \
               ($($t:tt)*) => { pub struct Two; };\n}\nm!(\u{e9});\n";
    assert_eq!(generated(src), ["One"]);
}

#[test]
fn an_empty_vis_fragment_does_not_match_at_the_end_of_its_group() {
    // rustc tries a fragment only where the next token may start it, and no token is not one,
    // so an empty `vis` does not match at the end of the call or of a group. With rustc 1.98
    // each call below takes `Two` in editions 2015 to 2024.
    for (rule, call) in [("$v:vis", ""), ("[$v:vis] $($t:tt)*", "[] x")] {
        let src = format!(
            "macro_rules! m {{\n    ({rule}) => {{ pub struct One; }};\n    \
             ($($t:tt)*) => {{ pub struct Two; }};\n}}\nm!({call});\n"
        );
        assert_eq!(generated(&src), ["Two"], "({rule}) m!({call})");
    }
    // An empty `vis` before a name matches.
    let src = "macro_rules! m {\n    ($v:vis $i:ident) => { pub struct One; };\n    \
               ($($t:tt)*) => { pub struct Two; };\n}\nm!(x);\n";
    assert_eq!(generated(src), ["One"]);
}

#[test]
fn a_call_uses_the_macro_that_rustc_resolves_by_name() {
    // rustc reads `r#m` as the name `m`, so the second definition shadows the first: rustc
    // 1.98 defines `Two` for each call below in editions 2015 to 2024.
    for (first, second, call) in [("m", "r#m", "m"), ("r#m", "m", "r#m")] {
        let src = format!(
            "macro_rules! {first} {{ () => {{ pub struct One; }} }}\n\
             macro_rules! {second} {{ () => {{ pub struct Two; }} }}\n{call}!();\n"
        );
        assert_eq!(generated(&src), ["Two"], "{first} {second} {call}");
    }
    // rustc compares names in Unicode normal form C: `e` with a combining acute accent is `é`,
    // and the Kelvin sign is `K`. rustc 1.98 defines `Two`; the expander does not normalize
    // names, so it does not expand the call.
    for (first, second) in [("\u{e9}", "e\u{301}"), ("K", "\u{212a}")] {
        let src = format!(
            "macro_rules! {first} {{ () => {{ pub struct One; }} }}\n\
             macro_rules! {second} {{ () => {{ pub struct Two; }} }}\n{first}!();\n"
        );
        assert_eq!(generated(&src), Vec::<String>::new(), "{first} {second}");
    }
    // A raw name alone, and a name that differs in ASCII, still resolve.
    let src = "macro_rules! r#m { () => { pub struct One; } }\n\
               macro_rules! n { () => { pub struct Two; } }\nr#m!();\n";
    assert_eq!(generated(src), ["One"]);
}

#[test]
fn a_repetition_operator_is_never_a_separator() {
    // rustc takes the first `*`, `+` or `?` after `$( .. )` as the operator, so `$($a:ident)+?`
    // is `$($a:ident)+` and then the token `?`. rustc 1.98 defines `One` for each call below in
    // editions 2015 to 2024.
    for (rep, call) in [("+?", "a ?"), ("*+", "a b +"), ("?*", "a *"), ("??", "a ?")] {
        let src = format!(
            "macro_rules! m {{\n    ($($a:ident){rep}) => {{ pub struct One; }};\n    \
             ($($t:tt)*) => {{ pub struct Two; }};\n}}\nm!({call});\n"
        );
        assert_eq!(generated(&src), ["One"], "{rep} {call}");
    }
}

#[test]
fn a_macro_whose_definition_rustc_rejects_is_not_expanded() {
    // rustc 1.98 rejects each of these definitions in editions 2015 to 2024, so no call of the
    // macro expands, whichever rule it would take.
    for rules in [
        // A fragment followed by a token outside its follow set.
        "($e:expr $t:tt) => { pub struct One; };",
        "($t:ty $u:ident) => { pub struct One; };",
        "($($e:expr),* $t:tt) => { pub struct One; };",
        "($($e:expr)? x) => { pub struct One; };",
        "($v:vis priv) => { pub struct One; };",
        "($p:pat r#if) => { pub struct One; };",
        // `?` with a separator.
        "($($e:ident),?) => { pub struct One; };",
        // A binding named twice.
        "($a:ident $a:ident) => { pub struct One; };",
        "($($a:ident)* ; $a:ident) => { pub struct One; };",
        // A repetition that matches no tokens.
        "($($($a:ident)*)*) => { pub struct One; };",
        "($($v:vis)*) => { pub struct One; };",
        // An unknown fragment, a missing one, or a repetition without an operator.
        "(a) => { pub struct One; }; ($x:foo) => {};",
        "(a) => { pub struct One; }; ($x) => {};",
        "(a) => { pub struct One; }; ($(x)) => {};",
        // Rules without a `;` between them.
        "(a) => { pub struct One; } (b) => {}",
    ] {
        let src = format!("macro_rules! m {{\n    {rules}\n}}\nm!(a);\nm!(a a);\nm!(1 a);\n");
        assert_eq!(generated(&src), Vec::<String>::new(), "{rules}");
    }
    // rustc 1.98 accepts these, and the call takes the first rule.
    for (rules, call) in [
        ("($($e:expr)*) => { pub struct One; };", "a"),
        ("($e:expr $(, $f:expr)*) => { pub struct One; };", "a, b"),
        (
            "($e:expr $(=> $f:ident)*) => { pub struct One; };",
            "a => b",
        ),
        ("($v:vis r#priv) => { pub struct One; };", "r#priv"),
        ("($v:vis struct) => { pub struct One; };", "pub struct"),
        ("($($v:vis),*) => { pub struct One; };", "pub"),
        ("($t:ty | $b:block) => { pub struct One; };", "u8 | {}"),
    ] {
        let src = format!("macro_rules! m {{\n    {rules}\n}}\nm!({call});\n");
        assert_eq!(generated(&src), ["One"], "{rules}");
    }
}

#[test]
fn dollar_crate_in_a_matcher_is_a_token_and_binds_nothing() {
    // rustc reads `$crate` in a matcher as one token, also before `:ident`, and no token of a
    // call written in a file is equal to it. rustc 1.98 defines `Two` for each call below in
    // editions 2015 to 2024; the expander read `$crate:ident` as a binding and listed `One`.
    for (rule, call) in [
        ("$crate:ident", "a"),
        ("$crate:ident", "crate"),
        ("$($crate:ident),*", "a, b"),
        ("$crate", "a"),
    ] {
        let src = format!(
            "macro_rules! m {{\n    ({rule}) => {{ pub struct One; }};\n    \
             ($($t:tt)*) => {{ pub struct Two; }};\n}}\nm!({call});\n"
        );
        assert_eq!(generated(&src), ["Two"], "({rule}) m!({call})");
    }
}

#[test]
fn a_separated_repetition_takes_an_empty_first_iteration() {
    // With a separator, an iteration may match no tokens: `$($($a:ident)*),*` reads `,,` as
    // three empty iterations. rustc 1.98 takes the first rule for each call below in editions
    // 2015 to 2024; the expander refused an empty first iteration and took the second rule.
    for (rule, call, names) in [
        ("$($($a:ident)*),*", ",,", vec!["One"]),
        (
            "$($($a:ident)*),*",
            ", Three, Four Five",
            vec!["One", "Three", "Four", "Five"],
        ),
        ("$($($a:ident)*),+", "", vec!["One"]),
        ("$($($a:ident)?);* .", "; Three ; .", vec!["One", "Three"]),
        ("$(),*", ",,", vec!["One"]),
    ] {
        let src = format!(
            "macro_rules! m {{\n    ({rule}) => {{ pub struct One; $($(pub struct $a;)*)* }};\n    \
             ($($t:tt)*) => {{ pub struct Two; }};\n}}\nm!({call});\n"
        );
        let src = if rule == "$(),*" {
            src.replace(" $($(pub struct $a;)*)*", "")
        } else {
            src
        };
        assert_eq!(generated(&src), names, "({rule}) m!({call})");
    }
}

#[test]
fn a_matcher_with_a_token_that_the_editions_lex_apart_is_not_matched() {
    // `c"x"` is one token from edition 2021 and the name `c` and a string before; `'r#a` is one
    // raw lifetime from edition 2021 and `'r`, `#` and `a` before. So rustc 1.98 takes the
    // first rule for each call below in editions 2015 and 2018 and the second one in 2021 and
    // 2024 (`k#a` does not compile there). The edition is unknown; the expander listed `Two`.
    for (rule, call) in [
        ("c\"x\"", "c \"x\""),
        ("'r#a", "'r # a"),
        ("k#a", "k # a"),
        ("[$x:ident c\"x\"]", "[a c \"x\"]"),
        ("$(c\"x\")*", "c \"x\" c \"x\""),
    ] {
        let src = format!(
            "macro_rules! m {{\n    ({rule}) => {{ pub struct One; }};\n    \
             ($($t:tt)*) => {{ pub struct Two; }};\n}}\nm!({call});\n"
        );
        assert_eq!(generated(&src), Vec::<String>::new(), "({rule}) m!({call})");
    }
    // A call that takes an earlier rule does not read that matcher.
    let src = "macro_rules! m {\n    (a) => { pub struct One; };\n    \
               (c\"x\") => { pub struct Two; };\n}\nm!(a);\n";
    assert_eq!(generated(src), ["One"]);
}

#[test]
fn a_macro_whose_transcriber_rustc_rejects_is_not_expanded() {
    // rustc 1.98 rejects each of these definitions in editions 2015 to 2024 when it reads the
    // transcriber of the second rule, so the call does not expand, though it takes the first
    // rule. `$$` and `${..}` are unstable there.
    for body in [
        // A repetition without an operator, or `?` with a separator.
        "$(a)",
        "$(a) () *",
        "($(a))",
        "$(a),?",
        // `$` before a token that is not a name, `(` or `{`.
        "$[a]",
        "$ +",
        "$ 1",
        "$'a",
        "$($x $[a])*",
        // Metavariable expressions.
        "$$",
        "${count($x)}",
        "${x}",
    ] {
        let src = format!(
            "macro_rules! m {{\n    () => {{ pub struct One; }};\n    \
             ($($x:ident)+) => {{ {body} }};\n}}\nm!();\n"
        );
        assert_eq!(generated(&src), Vec::<String>::new(), "{body}");
    }
    // rustc 1.98 accepts these, and the call defines `One`.
    for body in ["$", "$y $", "$(a)*", "$(a) x *", "$(a) $ *", "$($x)?", "$_"] {
        let src = format!(
            "macro_rules! m {{\n    () => {{ pub struct One; }};\n    \
             ($($x:ident)+) => {{ {body} }};\n}}\nm!();\n"
        );
        assert_eq!(generated(&src), ["One"], "{body}");
    }
}

#[test]
fn metavariable_names_are_compared_as_rustc_compares_names() {
    // rustc reads `$r#x` as `$x`: rustc 1.98 defines `One` and `Three` for these in editions
    // 2015 to 2024. The expander compared the names as written and left `$x` in the expansion.
    for (matcher, body) in [("$r#x:ident", "$x"), ("$x:ident", "$r#x")] {
        let src = format!(
            "macro_rules! m {{\n    ({matcher}) => {{ pub struct One; pub struct {body}; }};\n}}\n\
             m!(Three);\n"
        );
        assert_eq!(generated(&src), ["One", "Three"], "{matcher} {body}");
    }
    // rustc compares the names in Unicode normal form C, which the expander does not compute.
    // Here rustc 1.98 rejects the definition: the binding is named twice (`é` and `e` with a
    // combining accent; `K` and the Kelvin sign). The expander listed `One`.
    for matcher in ["$\u{e9}:ident $e\u{301}:ident", "$K:ident $\u{212a}:ident"] {
        let src =
            format!("macro_rules! m {{\n    ({matcher}) => {{ pub struct One; }};\n}}\nm!(a b);\n");
        assert_eq!(generated(&src), Vec::<String>::new(), "{matcher}");
    }
    // Here rustc puts `a` in place of the name in the other form. The expander left the name
    // there and listed `ONE` with a body that rustc never generates.
    let src = "macro_rules! m {\n    ($\u{e9}:ident) => { pub const ONE: &str = \
               stringify!($e\u{301}); };\n}\nm!(a);\n";
    assert_eq!(generated(src), Vec::<String>::new());
    // One name that is not ASCII, in one form, is expanded.
    let src = "macro_rules! m {\n    ($\u{e9}:ident) => { pub struct One; pub struct $\u{e9}; };\n}\n\
               m!(Three);\n";
    assert_eq!(generated(src), ["One", "Three"]);
}

#[test]
fn tokens_from_different_places_of_a_transcriber_stay_apart() {
    // rustc never joins two tokens that come from different places: a binding, a token of the
    // transcriber, a separator, or two iterations. The expander wrote them without a space
    // and parsed the text again. rustc 1.98 defines the items below in editions 2015 to 2024.
    //
    // `/` and `*` made a block comment, which hid `Hidden` and `B`.
    let src = "macro_rules! m {\n    ($a:tt, $b:tt) => {\n        pub const A: &str = \
               stringify!($a$b);\n        pub struct Hidden;\n        pub const B: &str = \
               stringify!($b$a);\n        pub struct One;\n    };\n}\nm!(/, *);\n";
    assert_eq!(generated(src), ["A", "Hidden", "B", "One"], "$a$b");
    let src = "macro_rules! m {\n    ($a:tt) => {\n        pub const A: &str = stringify!(/$a);\n\
               \x20       pub struct Hidden;\n        pub const B: &str = stringify!($a/);\n\
               \x20       pub struct One;\n    };\n}\nm!(*);\n";
    assert_eq!(generated(src), ["A", "Hidden", "B", "One"], "/$a");
    // `r` and a string made a raw string, which ends at another quote: the expander listed
    // `Evil` and `B`, which are text inside the string for rustc.
    let src = "macro_rules! m {\n    ($a:ident, $b:literal) => {\n        pub const A: &str = \
               stringify!($a$b);\n        pub struct One;\n    };\n}\n\
               m!(r, \"\\\"); pub struct Evil; pub const B: &str = stringify!(\\\"\");\n";
    assert_eq!(generated(src), ["A", "One"], "r and a string");
    // A separator after a binding, the end of an iteration before the start of the next one,
    // and the token after a repetition made `//` or `/*`. The text then did not parse, and
    // the call was not expanded.
    for (body, call) in [
        ("$($a)/ *", "m!(/, /);"),
        ("$(* $a /)*", "m!(x, y);"),
        ("$($a /)** 1", "m!(x, y);"),
    ] {
        let src = format!(
            "macro_rules! m {{\n    ($($a:tt),*) => {{ pub const A: &str = stringify!({body}); \
             pub struct One; }};\n}}\n{call}\n"
        );
        assert_eq!(generated(&src), ["A", "One"], "{body}");
    }
    // `struct` and a name that starts with a character that is not alphanumeric made one name.
    let src = "macro_rules! m {\n    ($n:ident) => { pub struct$n; };\n}\nm!(\u{2118});\n";
    assert_eq!(generated(src), ["\u{2118}"]);
}

#[test]
fn the_layout_of_a_call_is_not_in_the_signatures_of_its_items() {
    // A binding kept the space after its last token in the call, also before a token of the
    // transcriber. So `m!(u8 , a=>1)` gave `Vec<u8 >` and `fn a(&self)`, and `m!(u8, a => 1)`
    // gave `Vec<u8>` and `fn a (&self)`: a layout edit of a call changed the names and
    // signatures of its items, and neither form was that of the item written by hand.
    let mac = "pub trait Tr { fn get() -> u8; }\npub struct S;\nmacro_rules! m {\n    \
               ($t:ty, $n:ident => $v:expr) => {\n        \
               impl Tr for Vec<$t> { fn get() -> u8 { $v } }\n        \
               impl S { pub fn $n(&self) -> Vec<$t> { Vec::new() } }\n    };\n}\n";
    let tight = format!("{mac}m!(u8, a => 1);\n");
    let loose = format!("{mac}m!(u8 , a=>1);\n");
    for src in [&tight, &loose] {
        let o = outline::parse(src.as_bytes()).unwrap();
        let items: Vec<(String, &str)> = o
            .generated
            .iter()
            .map(|it| (it.qualified_name(), it.signature.as_str()))
            .collect();
        assert_eq!(
            items,
            [
                ("impl Tr for Vec<u8>".to_string(), "impl Tr for Vec<u8>"),
                ("<Vec<u8> as Tr>::get".to_string(), "fn get() -> u8"),
                ("impl S".to_string(), "impl S"),
                ("S::a".to_string(), "pub fn a(&self) -> Vec<u8>"),
            ],
            "{src}"
        );
    }
    assert_eq!(changes(&tight, &loose), Vec::<String>::new());
    // Reduced from reth's crates/concurrency/src/sync/iter.rs, where the call has a space
    // before `=>`.
    let src = "macro_rules! from_par {\n    ([$($g:tt)*] $item:ty => $coll:ty) => {\n        \
               impl<$($g)*> FromParallelIterator<$item> for $coll where Self: FromIterator<$item>, \
               $item: Send {}\n    };\n}\nfrom_par!([TItem] TItem => Vec<TItem>);\n";
    let o = outline::parse(src.as_bytes()).unwrap();
    assert_eq!(
        o.generated[0].signature,
        "impl<TItem> FromParallelIterator<TItem> for Vec<TItem> where Self: FromIterator<TItem>, \
         TItem: Send"
    );
    // The space between two tokens of the call that stay next to each other is kept.
    let src = "macro_rules! items { ($($t:tt)*) => { $($t)* }; }\n\
               items! { pub fn f<T: Tr>(a: &T) -> u8 { 1 } }\n";
    let o = outline::parse(src.as_bytes()).unwrap();
    assert_eq!(o.generated[0].signature, "pub fn f<T: Tr>(a: &T) -> u8");
}

#[test]
fn a_number_and_a_dot_from_different_places_stay_apart() {
    // `1.` and `1.` were written as `1.1.`, and `1.` and `x` as `1.x`. With a space after `1.`
    // in the call they were `1. 1.` and `1. x`, which are other tokens. So a layout edit of a
    // call changed the body of an item.
    let mac = "macro_rules! m {\n    ($p:tt, $q:tt) => {\n        \
               pub fn f() -> &'static str { stringify!($p$p$q) }\n    };\n}\n";
    for (tight, loose) in [
        ("m!(1., x);", "m!(1. , x);"),
        ("m!(1., 2);", "m!(1. , 2);"),
        ("m!(1., .);", "m!(1. , .);"),
    ] {
        let none: Vec<String> = Vec::new();
        assert_eq!(
            changes(&format!("{mac}{tight}\n"), &format!("{mac}{loose}\n")),
            none,
            "{tight}"
        );
    }
    // `1`, `.` and `5` are three tokens, not the number `1.5`: the same as in the item written
    // by hand.
    for (transcriber, call) in [("$p.$q", "m!(1, 5);"), ("$p$q 5", "m!(1, .);")] {
        let calls = format!(
            "macro_rules! m {{ ($p:tt, $q:tt) => {{ \
             pub fn f() -> &'static str {{ stringify!({transcriber}) }} }}; }}\n{call}\n"
        );
        let written = "pub fn f() -> &'static str { stringify!(1 . 5) }\n";
        let of_f: Vec<String> = changes(&calls, written)
            .into_iter()
            .filter(|c| c[1..].starts_with('f'))
            .collect();
        assert_eq!(of_f, Vec::<String>::new(), "{transcriber}");
    }
}

/// The greedy pairing of all candidate pairs, sorted best first, as `item-diff` did before it
/// kept short lists: the reference for `greedy_renames`.
fn renames_by_sorting(
    removed: &[Option<Vec<u32>>],
    added: &[Option<Vec<u32>>],
) -> Vec<(usize, usize, u8)> {
    use std::cmp::Reverse;
    let mut candidates = Vec::new();
    for (r, own) in removed.iter().enumerate() {
        let Some(own) = own else { continue };
        for (a, theirs) in added.iter().enumerate() {
            let Some(theirs) = theirs else { continue };
            let n = own.iter().filter(|k| theirs.contains(k)).count();
            if n == 0 {
                continue;
            }
            let kept = n * 100 / own.len();
            if kept >= 50 {
                candidates.push((Reverse(kept), Reverse(n), r, a));
            }
        }
    }
    candidates.sort();
    let (mut r_used, mut a_used) = (vec![false; removed.len()], vec![false; added.len()]);
    let mut pairs = Vec::new();
    for (Reverse(kept), _, r, a) in candidates {
        if !r_used[r] && !a_used[a] {
            r_used[r] = true;
            a_used[a] = true;
            pairs.push((r, a, kept as u8));
        }
    }
    pairs
}

#[test]
fn rename_pairing_equals_the_greedy_over_all_candidates() {
    // A fixed linear congruential generator: the same cases on every run.
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = |n: u64| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % n
    };
    for case in 0..3000 {
        // Few keys and many files, so that lists are cut and computed again.
        let keys = 1 + next(12) as u32;
        let files = |count: u64, next: &mut dyn FnMut(u64) -> u64| -> Vec<Option<Vec<u32>>> {
            (0..count)
                .map(|_| {
                    if next(8) == 0 {
                        return None;
                    }
                    let mut ks: Vec<u32> = (0..1 + next(4))
                        .map(|_| next(u64::from(keys)) as u32)
                        .collect();
                    ks.sort_unstable();
                    ks.dedup();
                    Some(ks)
                })
                .collect()
        };
        let removed = files(next(150), &mut next);
        let added = files(next(150), &mut next);
        let (pairs, _) = query::greedy_renames(&removed, &added, keys as usize);
        assert_eq!(
            pairs,
            renames_by_sorting(&removed, &added),
            "case {case}: {removed:?} {added:?}"
        );
    }
}
