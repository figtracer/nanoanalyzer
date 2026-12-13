# Proofs: r15-na

Round-15 verification of nanoanalyzer: an audit of the round-14 port of rustc's macro
definition checks against the rustc 1.98.0 source (`rustc_expand/src/mbe/macro_rules.rs`,
`quoted.rs`, `macro_check.rs`, `rustc_parse/src/parser/nonterminal.rs`), and a fuzzer that
generates whole definitions and their calls together. Branch `swarm/r15-na`, from
`origin/main` efa974c. All local runs use this round's target directories and stores only.

Local runs: macOS 26.5 (arm64), rustc 1.98.0. Linux run: GitHub Actions, workflow
`.github/workflows/proof.yml` on `proof/r15-na-final` (the tip plus the workflow and the
fuzzer), run 49091892916; see "Linux proof" below.

Terms: *base* is efa974c and *tip* is 324a3f1: the fixes end at f8e14f1, 736af53 formats the
tests, and d434af9 and 324a3f1 are refactors (one reader for the tail of a repetition, used
by the matcher, the transcriber and both definition checks; one `bare` helper for raw names).
Every number below was measured again on 324a3f1 and is the same as on f8e14f1. A call is
*declined* when it does not expand. rustc 1.98 decides every case in editions 2015, 2018, 2021
and 2024: a module that does not compile in an edition is invalid there, and the items of the
others come from `RUSTC_BOOTSTRAP=1 rustc -Zunpretty=expanded`.

## Findings

| id | defect | test (itemdiff) | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| r15-na-1 | the matcher read `$crate:ident` as a binding named `crate`. rustc reads `$crate` as one token, also before `:`, and no token of a call in a file is equal to it. `($crate:ident) => One; ($($t:tt)*) => Two` with `m!(a)`: rustc defines `Two`, the expander listed `One` | `dollar_crate_in_a_matcher_is_a_token_and_binds_nothing` | a8b6001 | 9173383 |
| r15-na-2 | the matcher refused an iteration that matches no tokens, also in a repetition with a separator, where rustc allows it. `($($($a:ident)*),*)` with `m!(,,)` or `m!(, A)`, `($(),*)` with `m!(,,)`: rustc takes the rule, the expander took the next one | `a_separated_repetition_takes_an_empty_first_iteration` | d042cce | 86b416b |
| r15-na-3 | a matcher token that the editions lex apart (`c"x"`, `'r#a`, `k#a`) was matched as one token in every edition. `(c"x") => One; ($($t:tt)*) => Two` with `m!(c "x")`: rustc defines `One` in editions 2015 and 2018 and `Two` in 2021 and 2024; the expander listed `Two`. Round 13 covered these tokens only in calls | `a_matcher_with_a_token_that_the_editions_lex_apart_is_not_matched` | dffcbce | 1beced6 |
| r15-na-4 | a macro whose transcriber rustc rejects when it reads the definition still expanded: a repetition without an operator, `?` with a separator, `$[..]`, `$` before a token that is not a name, `$$` and `${..}` (unstable in 1.98). rustc defines no items, also for a call that takes another rule; the expander listed them. Round 14 ported only the matcher checks | `a_macro_whose_transcriber_rustc_rejects_is_not_expanded` | f28e303 | 593ef25 |
| r15-na-5 | metavariable names were compared as written. rustc reads `$r#x` as `$x` and compares names in normal form C. So `($é:ident $é:ident)` with the second name as `e` + U+0301 (or `$K` and the Kelvin sign) is a duplicate binding that rustc rejects, and the expander listed `One`; a transcriber that names a binding in its other form kept the text `$é`, so the item got a body that rustc never generates; `$r#x` against `$x` was declined | `metavariable_names_are_compared_as_rustc_compares_names` | 6b81a6f | f8e14f1 |

The fixes change the stored generated items, so `INDEX_VERSION` goes from 25 to 26 (one bump at
9173383 covers the round; the intermediate commits share it, so reuse a store across them only
from scratch). The outline `FORMAT` stays 5.

## Reproduction

Each test runs alone with `cargo test --locked --test itemdiff <test>`. Local output (scratch
`tools/proofs.sh`), at each test-only commit and then at its fix commit:

```
== a8b6001 dollar_crate_in_a_matcher_is_a_token_and_binds_nothing
test dollar_crate_in_a_matcher_is_a_token_and_binds_nothing ... FAILED
assertion `left == right` failed: ($crate:ident) m!(a)
  left: ["One"]
 right: ["Two"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 42 filtered out; finished in 0.00s
== 9173383 dollar_crate_in_a_matcher_is_a_token_and_binds_nothing
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 42 filtered out; finished in 0.00s
== d042cce a_separated_repetition_takes_an_empty_first_iteration
test a_separated_repetition_takes_an_empty_first_iteration ... FAILED
assertion `left == right` failed: ($($($a:ident)*),*) m!(,,)
  left: ["Two"]
 right: ["One"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 43 filtered out; finished in 0.00s
== 86b416b a_separated_repetition_takes_an_empty_first_iteration
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 43 filtered out; finished in 0.00s
== dffcbce a_matcher_with_a_token_that_the_editions_lex_apart_is_not_matched
test a_matcher_with_a_token_that_the_editions_lex_apart_is_not_matched ... FAILED
assertion `left == right` failed: (c"x") m!(c "x")
  left: ["Two"]
 right: []
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 44 filtered out; finished in 0.00s
== 1beced6 a_matcher_with_a_token_that_the_editions_lex_apart_is_not_matched
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 44 filtered out; finished in 0.00s
== f28e303 a_macro_whose_transcriber_rustc_rejects_is_not_expanded
test a_macro_whose_transcriber_rustc_rejects_is_not_expanded ... FAILED
assertion `left == right` failed: $(a)
  left: ["One"]
 right: []
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 45 filtered out; finished in 0.00s
== 593ef25 a_macro_whose_transcriber_rustc_rejects_is_not_expanded
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 45 filtered out; finished in 0.00s
== 6b81a6f metavariable_names_are_compared_as_rustc_compares_names
test metavariable_names_are_compared_as_rustc_compares_names ... FAILED
assertion `left == right` failed: $r#x:ident $x
  left: []
 right: ["One", "Three"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 46 filtered out; finished in 0.00s
== f8e14f1 metavariable_names_are_compared_as_rustc_compares_names
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 46 filtered out; finished in 0.00s
```

The test of r15-na-5 stops at its first case, a decline. With that case removed, the base
binary also fails the next ones: it lists `One` for both duplicate bindings and `ONE` for the
transcriber that names the binding in its other form (checked with the base binary and
`item-diff`).

Every case in the tests was checked with rustc 1.98 in the four editions: the rejected
definitions fail to compile in each, the edition cases define `One` in 2015 and 2018 and `Two`
in 2021 and 2024 (`k#a` does not compile there), and the other cases define the items that the
test expects in each.

## Why the fixes are complete

- r15-na-1: `parse_matcher` now takes `$crate` first, as `shape` (the definition check)
  already did, and makes it a literal that no call token equals: the lexer never joins `$` and
  `crate`. A binding cannot be named `crate`, so `transcribe` cannot meet one either.
- r15-na-2: the progress check `q == pos` now applies only without a separator. There rustc
  rejects a repetition that can match nothing (`check_lhs_no_empty_seq`), so the check never
  fires on a definition that rustc accepts, and it still bounds the recursion. With a
  separator each further iteration takes the separator, so the matcher still ends. Where
  rustc sees two parses (`m!()` under `$($($a:ident)*),*`), it rejects the call; that is outside
  the contract, as in round 13.
- r15-na-3: a rule whose matcher holds such a token has no matcher (`None`). A call that
  reaches that rule is declined; a call that an earlier rule takes still expands. The
  transcriber needs no check: its tokens are copied as text, and the calls inside an
  expansion are not expanded.
- r15-na-4: `transcriber_rejected` follows rustc's `parse_tree` for a rule body: after `$`
  come a name, a `(..)` with an operator (and a separator only before `*` or `+`), or the end
  of the group. Anything else rejects the macro. `$$` and `${..}` are errors on stable rustc
  1.98; with the nightly feature they are valid, and then the expander declines, since
  `transcribe` does not implement them. The lints of `macro_check.rs`
  (`meta_variable_misuse`) are allowed by default and are not checked.
- r15-na-5: binding names lose `r#` in the matcher and in the transcriber. If the
  metavariable names of a rule (bound or used) differ and one is not ASCII, the macro is not
  expanded: normal form C can make such names equal (also a name that is not ASCII and an
  ASCII one, as the Kelvin sign and `K`), and the expander does not compute it. One name that
  is not ASCII, in one form, still expands.

## Audit of the round-14 port (r14-na-3)

`shape`, `first`, `check_follow` and `in_follow` were compared line by line with
`quoted::parse`, `parse_sep_and_kleene_op`, `FirstSets::first`, `check_matcher_core`,
`is_in_follow`, `check_lhs_no_empty_seq` and `Token::can_begin_type` of rustc 1.98.0. No
difference was found in what they accept: FIRST and LAST sets of nested repetitions, the
separator in the suffix set, `$crate` as a token, an empty `vis` (`nonterminal_may_begin_with`
admits it only before the tokens that the follow set of `vis` holds, so the port's rule is
equivalent), `pat_param`, `expr_2021` (accepted in every edition), `block`, `ident`,
`lifetime`, `literal`, `tt`, `item` and `meta` (any follower), `guard` (unstable: rejected).
`pat` keeps the follow set of edition 2021, as documented. The only hard error of
`macro_check.rs` is the duplicate binding, which the port has. The defects of this round are
beside the port: the matcher disagreed with `shape` on `$crate` (r15-na-1), the port did not
read transcribers (r15-na-4), and names were compared by bytes (r15-na-5).

Definition fuzzer of round 14 (rewritten, scratch `tools/deffuzz.py`, seeds 2301-2310, 5000
random matchers in a second rule while the first rule always matches): base and tip the same,
2233 accepted by rustc and all expanded, 2767 rejected and none expanded.

## Clean attacks

- New fuzzer (scratch `tools/fuzz15.py`, also `.github/proof/fuzz15.py` on the proof
  branch): each case is a module with a random `macro_rules!` of 1 to 3 rules (matchers with
  repetitions nested up to 3 deep, separators, groups, all 15 fragment kinds, `$crate`,
  `r#` and NFC names, edition-lexed tokens) and one call generated from one of its matchers,
  with 21% of the calls then mutated. Each transcriber defines `One`, `Two` or `Three`, a
  struct for each bound `ident` and a `const _` for each other binding and each iteration, so
  the items show the rule, the bindings and the iteration counts. A case is wrong if the
  expander lists items that differ from rustc's in an edition where the module compiles, or if
  it expands a call of a macro whose definition compiles in no edition. Seeds 1501-1532, 400
  calls each (12800 calls x 4 editions):

  | binary | agree | declined | rustc invalid | wrong items | wrong (rejected definition) |
  | --- | --- | --- | --- | --- | --- |
  | base | 5137 | 1500 | 6057 | 21 (6 `$crate`, 6 empty iteration, 9 edition tokens) | 85 (transcribers) |
  | tip | 5015 | 1643 | 6142 | 0 | 0 |

  The tip declines 24.7% of the 6658 calls that compile in some edition (base 22.5%). The
  fuzzer uses `c"x"`, `'r#a` and names that are not ASCII far more often than real code does;
  on seeds 1503 and 1506, 29 of the 45 calls that only the tip declines are of those kinds,
  and the others belong to macros with a rejected transcriber.
- rustc itself: on case 119 of seed 1518 (`$($($($x0:ident &)?);+)++` with
  `m!(Q14&;;+;Q15&;inx)`), rustc 1.98 took 16.7 GB in 40 s and was killed. nanoanalyzer
  declines that call in 0.03 s. Every rustc run of the tools now has an 8 s deadline, and such
  a case counts as invalid.
- Round-14 changes: name resolution (`r#m`, a macro that an expansion defines after a local one
  of its name, `#[macro_use]` in an expansion, `r#try`) and calls inside expansions: where the
  expander lists items, rustc defines them, or rustc rejects the code (`E0659`, ambiguous).
- Transcription probes: `$_`, `$` as a separator, keyword binding names (`$type`, `$self`),
  a nested `macro_rules!` in a transcriber, bindings at two depths, a repetition over two
  lists: the expander's items are rustc's.
- The round-12 corpus `tests/data/macro_rules_oracle.txt` (8850 calls): unchanged, 7250
  expanded and 1600 declined, 0 wrong.
- Real code (scratch `tools/realoracle.py`, rewritten after the round-12 tool was lost; it
  finds 147 distinct cases, 206 calls, where the old one found 150 and 209) on the local
  macro calls of reth 76bed73 and stateless 7df3897: base 201 subset, 5 declined, 0 wrong; tip
  the same.
- `--format json item-diff C~1 C` over the last 60 first-parent commits of reth and stateless
  (119 diffs, 5455 changes; the root commit of stateless has no parent): base and tip
  byte-identical.

## Rejected

- A call that rustc rejects can still expand here: an ambiguous parse (`m!()` under
  `$($($a:ident)*),*`), a transcriber repetition with `+` and no iterations, an invalid raw
  name such as `$r#_`. Code that does not compile is outside the contract, as in rounds 13 and 14. Rejected
  definitions differ: no call of such a macro compiles, and the check needs no knowledge of
  the call.
- With `#![feature(macro_metavar_expr)]` on nightly, a macro that uses `$$` or `${..}` in any
  rule is valid, and no call of it expands here. A decline, now documented in design.md.
- Two punctuation tokens that come from different bindings and touch in the expansion text
  (`$a$b` with `&` and `&`) are written joined, where rustc keeps two tokens. By inspection,
  code that compiles in both readings (`&&`, `||`, `<<`, `>>`) has the same items. Not fuzzed.

## Linux proof

Run 49091892916 on `proof/r15-na-final` (324a3f1 plus the workflow), all 19 jobs green; run
49091376151 on 736af53, before the refactors, gave the same results. Jobs: the suite (fmt,
clippy, tests); each of the five tests failing at its test-only commit and passing at the tip;
the matrix in its 7 columns; and `fuzz15.py` on 30 more seeds, 1533-1562, 400 calls each,
with rustc 1.98.0 in the four editions (12000 calls):

| binary | agree | declined | rustc invalid | wrong items | wrong (rejected definition) |
| --- | --- | --- | --- | --- | --- |
| base | 4796 | 1325 | 5808 | 10 | 61 |
| tip | 4720 | 1411 | 5869 | 0 | 0 |

The job fails if the tip has one wrong case or if the base has none.

## Checks at the tip

Local, at the tip: `cargo fmt --all --check`, `cargo clippy --all-targets --locked -- -D
warnings` and `cargo test --locked` pass (index 33, itemdiff 46 and 1 ignored, queries 28,
source 21, synth_edits 1). `python3 bench/itemdiff/test_score.py` passes. The three scorers
with `--check` on a clone of stateless pass with counters unchanged: item-diff precision and
recall 1.0000; queries "no score dropped by more than 0.005, counters unchanged"; holdout "no
hit rate dropped by more than 0.005".
