# Proofs: r14-na

Round-14 verification of nanoanalyzer. Half A attacks the `macro_rules!` expander again; half
B attacks the store, paths, queries and the CLI. Branch `swarm/r14-na`, from `origin/main`
c48480d. All local runs use this round's target directory and stores only.

Local runs: macOS 26.5 (arm64), rustc 1.98.0. Linux run: GitHub Actions, workflow
`.github/workflows/proof.yml` on `proof/r14-na-final` (the tip plus the workflow), run
49076526501 (all 16 jobs green): suite, the four test-only checks failing and the tip passing,
and the matrix in its 7 columns.

Terms: *base* is c48480d and *tip* is 9a02b09 (later commits only add docs). A call is
*declined* when it does not expand. Rule choices are decided by rustc 1.98 in editions 2015,
2018, 2021 and 2024, as in rounds 12 and 13: each case is a module whose macro defines `One`
in its first rule and `Two` (or `Three`) in the next; each disagreement is compiled alone per
edition, and an edition where it does not compile counts as invalid.

## Findings

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| r14-na-1 | a call found its macro by the name as written. rustc reads `r#m` as `m` and compares names in normal form C, so `macro_rules! m {..One..}` `macro_rules! r#m {..Two..}` `m!();` defines `Two` (also `é`/`e`+U+0301, `K`/Kelvin sign, `a·b`/`a`U+0387`b`); the expander used the first macro and listed `One` | `a_call_uses_the_macro_that_rustc_resolves_by_name` (itemdiff) | 6b46ba1 | d113096 |
| r14-na-2 | the expander read `$(..)+?` as separator `+` and operator `?`; rustc takes the first `*`, `+` or `?` as the operator, then a literal token. `($($a:ident)+?)` against `m!(a ?)` took the second rule (also `*+`, `?*`, `??`) | `a_repetition_operator_is_never_a_separator` (itemdiff) | beec212 | 672508a |
| r14-na-3 | macros whose definition rustc rejects still expanded: a fragment followed by a token outside its follow set (`$e:expr $t:tt`, `$t:ty $u:ident`, `$($e:expr)? x`, `$v:vis priv`), `?` with a separator, a binding named twice, a repetition that matches no tokens, an unknown or missing fragment specifier, a repetition without an operator, rules without `;` between them. rustc defines no items; the expander listed them | `a_macro_whose_definition_rustc_rejects_is_not_expanded` (itemdiff) | 83a082d | e17684f |
| r14-na-4 | a macro whose expansion defines itself again and calls itself (two lines, rustc: "recursion limit reached") made the expander recurse into each expansion until the parse process overflowed its stack. Every command that derives the file failed: `nanoanalyzer: src/lib.rs: the parser overflowed its stack` | `a_macro_that_redefines_and_calls_itself_does_not_stop_the_command` (index) | 92f47b7 | 9a02b09 |

The fixes of r14-na-1 to -3 change the stored generated items, so `INDEX_VERSION` goes from 24
to 25 (one bump at d113096 covers the round; the intermediate commits share it, so reuse a
store across them only from scratch). r14-na-4 changes no stored record: the items of calls
inside an expansion were already dropped. The outline `FORMAT` stays 5.

## Reproduction

Each test runs alone with `cargo test --locked --test <file> <test>`. Local output (scratch
`tools/proofs.sh`), at each test-only commit and then at its fix commit:

```
== 6b46ba1 a_call_uses_the_macro_that_rustc_resolves_by_name
test a_call_uses_the_macro_that_rustc_resolves_by_name ... FAILED
assertion `left == right` failed: m r#m m
  left: ["One"]
 right: ["Two"]
== d113096 a_call_uses_the_macro_that_rustc_resolves_by_name
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 39 filtered out; finished in 0.00s
== beec212 a_repetition_operator_is_never_a_separator
test a_repetition_operator_is_never_a_separator ... FAILED
assertion `left == right` failed: +? a ?
  left: ["Two"]
 right: ["One"]
== 672508a a_repetition_operator_is_never_a_separator
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 40 filtered out; finished in 0.00s
== 83a082d a_macro_whose_definition_rustc_rejects_is_not_expanded
test a_macro_whose_definition_rustc_rejects_is_not_expanded ... FAILED
assertion `left == right` failed: ($e:expr $t:tt) => { pub struct One; };
  left: ["One", "One"]
 right: []
== e17684f a_macro_whose_definition_rustc_rejects_is_not_expanded
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 41 filtered out; finished in 0.00s
== 92f47b7 a_macro_that_redefines_and_calls_itself_does_not_stop_the_command
test a_macro_that_redefines_and_calls_itself_does_not_stop_the_command ... FAILED
ExitStatus(unix_wait_status(256)): nanoanalyzer: src/lib.rs: the parser overflowed its stack
== 9a02b09 a_macro_that_redefines_and_calls_itself_does_not_stop_the_command
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 32 filtered out; finished in 0.37s
```

Every case in the tests was checked with rustc 1.98 in the four editions: the rejected
definitions fail to compile in each, and the accepted ones and the name and repetition cases
define the item the test expects in each.

## Why the fixes are complete

- r14-na-1: the call's name and each definition's name lose `r#` before they are compared. The
  last definition in scope whose name may be the call's is taken; if its name is not the
  same and either one is not ASCII (so normal form C may make them equal), the call is
  declined. A name that differs in ASCII is never the same in normal form C.
- r14-na-2: `repetition_tail`, used by matcher and transcriber, now takes a first operator
  token as the operator, as rustc's `parse_sep_and_kleene_op` does.
- r14-na-3: `MacroRules::parse` now runs rustc's definition checks on every rule (a matcher
  shape that keeps all fragment kinds, `item` and `meta` too): fragment specifiers, duplicate
  bindings, separators and operators, `check_lhs_no_empty_seq`, and `check_matcher_core`
  with FIRST sets and `is_in_follow`. A rejected rule makes the whole macro expand nothing, as
  in rustc, and it still shadows earlier macros of its name. Checked against rustc with a
  definition fuzzer (scratch `tools/deffuzz.py`, seeds 23-72, 25000 random matchers in a
  second rule while the first rule always matches): base expanded all 14169 rejected
  definitions; tip 0. Accepted: 10816, all expanded by base and tip. 15 definitions are
  accepted only in editions 2015 and 2018 (`pat` followed by `|`): tip declines them, since
  the edition is unknown. Known limit: `$x:r#ident` and doc comments in matchers are handled
  as rustc 1.98 does on the fuzzed shapes; other unstable forms (`${..}`, `$$`) were already
  declined.
- r14-na-4: calls inside an expansion are not expanded at all, as design.md already said.
  Their items were dropped before, so no output changes; the recursion is gone.

## Clean attacks

Half A (expander):

- New fuzzer (scratch `tools/fuzz14.py`): the round-13 families (40%) plus glued and split
  punctuation (`>>=`, `> >=`, `..=`, `...`, `::`/`: :`, `=>`, `<-`, `#!`, `$ crate`,
  `'a:`, `&& =`), random matchers built with calls that fit them, macro names (`r#`, NFC,
  Kelvin, `·`), definition and call delimiters with and without `;`, and textual scope (up to
  three definitions and one call across nested `#[macro_use]` and plain inline modules).
  Seeds 1401-1430, 400 calls each (12000 calls x 4 editions):

  | binary | agree | declined | rustc invalid | wrong rule | wrong (rejected definition) |
  | --- | --- | --- | --- | --- | --- |
  | base | 6998 | 1321 | 2068 | 594 (570 names, 24 repetitions) | 1019 |
  | tip | 7042 | 1871 | 3087 | 0 | 0 |

- Probes with rustc: `$crate` and `$$` in calls and transcribers, metavariable expressions
  (`${count()}`, `${ignore()}`, `${concat()}`: unstable in 1.98, tip declines), `literal`
  with `-` (`- 1`, `-"s"`, `--1`), `block` with `unsafe {}`, `meta`, `..= b`, `a ..= b ..=
  c`, `1 ... 2`, `a: :b` for `ty`/`path`, `[]`/`()` definition bodies, `m![..]`/`m!{..}`,
  transcriber errors rustc reports (repetition without operator or without repeating
  variables): base and tip agree with rustc or rustc rejects the call.
- The round-12 corpus `tests/data/macro_rules_oracle.txt` (8850 calls): unchanged, 7250
  expanded and 1600 declined, 0 wrong.
- Real code (scratch `realoracle.py` of round 12) on every local macro call of reth and
  stateless, 150 distinct cases, 209 calls: base 204 subset, 5 declined, 0 wrong; tip the
  same.
- `--format json item-diff C~1 C` over the last 60 first-parent commits of reth and stateless
  (119 diffs, 5455 changes; the root commit of stateless has no parent): base and tip
  byte-identical.

Half B (outside the expander):

- Store: 6 concurrent cold `item-diff HEAD~30 HEAD` on a reth clone sharing one store, 2
  rounds: 12 identical outputs, no temp files left. Then 478 records damaged (emptied, cut
  to 3 bytes, a byte appended, a bit flipped): output byte-identical, damaged records
  derived again. Writes under `ulimit -f 0` and `ulimit -f 2` (EFBIG, as a full disk): one
  line `nanoanalyzer: <tmp path>: File too large (os error 27)`, status 1, no temp file left;
  a later run without the limit succeeds.
- Paths: `src/a.rs` and `src/A.rs` in one tree (macOS folds case in the worktree only), a
  non-UTF-8 name renamed to another, a name with the text `\xff`, space, tab, quote, newline,
  a directory named `d.rs`, a file named `.rs`, a symlink to a `.rs` file (not followed, as
  documented): outline, symbols, refs and item-diff list each file once, with the
  documented escapes.
- File contents: invalid UTF-8 in a comment, a BOM, CRLF lines, a NUL byte: outlines list
  every item; `refs` finds names after the bad bytes.
- CLI: empty repository, a blob id as revision, `HEAD^{tree}`, `HEAD..HEAD` (unknown
  revision), revisions past a shallow boundary (unknown revision; inside it works), a bare
  repository, `-C` to a missing directory or a non-repository, `./path`, `src//lib.rs`,
  `src/`, empty names for `defs`, `refs` and `symbols`, `--limit 0`, `-1` and 2^66, extra
  arguments, `--format xml`: each is correct output or one line on stderr and status 1 (or
  usage and status 2).

## Rejected

- Control characters in paths (a newline or tab in a file name) are printed as they are in
  text output, so such a name can split a line. Only bytes that are not UTF-8 are escaped,
  as design.md documents; `--format json` escapes them. A display choice, not a defect.
- A call that rustc rejects (local ambiguity, `--1` as a `literal`, a stray `;` after
  `m!{}`) can still expand here. Code that does not compile is outside the contract, as in
  round 13. Rejected definitions (r14-na-3) differ: rustc rejects every call of such a macro,
  and the check needs no knowledge of the call.
- `outline HEAD /src/lib.rs` takes a leading `/` and `./src/lib.rs` does not. Harmless.

## Checks at the tip

Local, at the tip: `cargo fmt --all --check`, `cargo clippy --all-targets --locked -- -D
warnings` and `cargo test --locked` pass (index 33, itemdiff 41 and 1 ignored, queries 28,
source 21, synth_edits 1). `python3 bench/itemdiff/test_score.py` passes. The three scorers
with `--check` on a blobless clone of stateless pass with counters unchanged: item-diff
precision and recall 1.0000; queries "no score dropped by more than 0.005, counters
unchanged"; holdout "no hit rate dropped by more than 0.005".
