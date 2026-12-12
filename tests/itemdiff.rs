//! `item-diff` edge cases: what counts as a change and what does not.

use nanoanalyzer::{
    outline,
    query::{self, Change},
};

/// The changes between two versions of one file, in the compact form `+name`, `-name`,
/// `~name s=.. b=.. a=..`, `+use path`, `~toplevel label`.
fn changes(before: &str, after: &str) -> Vec<String> {
    let old = outline::parse(before.as_bytes());
    let new = outline::parse(after.as_bytes());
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
        Change::UseAdded(u) => format!("+use {}", u.path),
        Change::UseRemoved(u) => format!("-use {}", u.path),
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
