//! How many times a cold outline lexes a file. Its own test binary, since the counter is one
//! per process.

use nanoanalyzer::outline;

/// The nesting bound lexed each file, and the parser lexed it again: two lexes per file, and
/// two more per macro call that expands.
#[test]
fn a_cold_outline_lexes_each_file_once() {
    let cases = [
        ("pub fn a() {}\n", 1),
        ("mod x {\n    pub struct S;\n    impl S {}\n}\n", 1),
        // The file, then the expansion of `m!()`.
        ("macro_rules! m { () => { fn g() {} } }\nm!();\n", 2),
    ];
    for (text, lexes) in cases {
        let before = outline::lexes();
        outline::parse(text.as_bytes()).unwrap();
        assert_eq!(outline::lexes() - before, lexes, "{text}");
    }
}
