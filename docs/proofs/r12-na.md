# Proofs: r12-na

Round-12 verification of nanoanalyzer: a `macro_rules!` expander that is safe by construction.
A call expands only where rustc's choice of rule is certain; otherwise it does not expand.
Branch `swarm/r12-na`, from `origin/main` 2bcdc76. All local runs use this round's target
directory and stores only.

Local runs: macOS 26.5.1 (arm64), rustc 1.98.0. Linux run: GitHub Actions, workflow
`.github/workflows/proof.yml` on `proof/r12-na-final` (tip b022156 plus the workflow): suite,
the four test-only checks failing and the tip passing, and the matrix in its 7 columns.

Terms: *base* is 2bcdc76 and *tip* is b022156. A call is *declined* when it does not expand.

## Findings

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| r12-na-1 | a `ty`, `path`, `expr`, `stmt` or `pat` fragment takes tokens rustc leaves to the next matcher (`a b`, `u8 u16`, `Some(x) y`, `u8 - 1`), matches where rustc does not start it (`struct`, `+ y`, `&a` for a `path`), reads a `path` as a `ty`, and assumes edition 2021 (`_`, `const { 1 }`, `A \| B`, `gen`), so a call takes a rule rustc does not take | `a_fragment_ends_where_rustc_ends_it_or_the_call_is_not_expanded`, `local_macro_calls_take_the_rule_rustc_takes_in_every_edition` | 1af90bb | 6d9eb43 |
| r12-na-2 | a `vis` takes `(crate::A)` after `pub` as a restriction because the group starts with `crate` | `a_vis_fragment_takes_only_the_restrictions_rustc_takes` | 3ff6159 | 7890768 |
| r12-na-3 | `c"s"` is one literal from edition 2021 but the name `c` and a string before, so `m!(c"s")` under `($x:tt)` takes the first rule where rustc 2015 and 2018 take the second | `a_call_with_a_c_string_is_not_expanded` | 88e2046 | b022156 |

Each fix changes the stored generated items, so `INDEX_VERSION` goes from 14 to 15 (r12-na-1),
16 (r12-na-2) and 17 (r12-na-3), now `17-ra_ap_syntax-0.0.370-e2021`. The outline `FORMAT`
stays 5.

Every rule choice below was decided by rustc 1.98 itself: each case is a module with a macro
whose first rule defines `One` and whose second defines `Two`, expanded with
`RUSTC_BOOTSTRAP=1 rustc -Zunpretty=expanded` in editions 2015, 2018, 2021 and 2024.
`-Zunpretty=expanded` also prints a rule after rustc recovers from a parse error in the call
(as in `m!(&Foo<"s"> ?)`, "invalid `?` in type"). So every case where nanoanalyzer and rustc
disagree is compiled alone with `rustc --emit=metadata` per edition, and an edition where it
does not compile counts as invalid. All counts below are after this check.

## Target 1: how often rule choice depends on an ambiguous fragment end

Scratch tool `measure/` links base's `expand.rs` with a tracer and records, for every call of
a local `macro_rules!` that base expands, the rule chosen and each fragment's tokens.

| corpus | calls | base expands | with a `ty`/`expr`/`pat`/`stmt` fragment | such a fragment holds `<`, `\|`, `as` or `,` | and the macro has more than one rule |
| --- | --- | --- | --- | --- | --- |
| registry (122348 files, 3528 crate versions) | 51570 | 47218 | 29728 | 6493 | 1817 |
| reth 76bed73b88 (1402 files) | 145 | 143 | 70 | 32 | 0 |
| stateless 7df3897 (48 files) | 64 | 64 | 3 | 0 | 0 |

The last column is the set where a wrong end could pick another rule. It is 3.8% of the
registry calls base expands, and none in reth or stateless. Base fragments in the registry
also include juxtaposed tokens, such as a `ty` of `I I I I I I`, which rustc never reads as
one type.

## Target 2: design

A rule does not match where rustc cannot start its fragment (`cannot_begin`: punctuation and
reserved words per fragment, as rustc's `nonterminal_may_begin_with`). Otherwise the fragment
is read by `Reader`, a recursive-descent reader over a sub-grammar of Rust:

- It takes only tokens that rustc also takes in that position, and ends only before a token
  where rustc certainly ends (`Reader::ends`: end of input, a name or a literal after any
  complete fragment; `,` `;` `=>` after an `expr` or `stmt`; operators, `as`, `where`, `{`,
  `[` after a `ty` or `path`; `,` `=>` `=` `if` `in` `:` after a `pat`, plus `|` after a
  `pat_param`).
- Where it cannot tell, it sets `unsure`, and the whole call is declined, because a later rule
  must not be tried until every earlier rule has certainly failed.
- Edition-dependent input declines: `async`, `dyn`, `try` and `gen` are not names; `_` and
  `const {}` do not start an `expr`; a top-level `|` in a `pat`; a C string anywhere in a call.
- Delimited groups are one token. Closures without a return type are prefixes, as in rustc.
  After a range, rustc ends the operator loop, so an operator after a range declines. A `<`
  after a whole cast type is a comparison, since the type has taken any generic arguments.
  Nesting is capped at 256 levels.

Kept fractions, tip against base (expansion text compared byte by byte):

| corpus | base expands | same expansion | declined | other expansion | newly expanded |
| --- | --- | --- | --- | --- | --- |
| reth | 143 | 143 (100%) | 0 | 0 | 0 |
| stateless | 64 | 64 (100%) | 0 | 0 | 0 |
| registry | 47218 | 46945 (99.42%) | 24 (0.05%) | 249 | 18 |

The loss is small, so the design is adopted as is.

- The 24 declined registry calls: gungraun-runner 0.19.4 and 0.20.1 (14, `"a" | "b"` at the
  top of a `pat`, edition-dependent), chan 0.1.23 (4, `chan::async()`, where `async` is a
  name only in edition 2015), arbitrary 1.4.2 and 1.5.0 (4, `|b| ..b`, a range in a closure),
  time 0.3.53 and 0.3.55 (2, doc comments in a `ty` fragment, which base read as part of
  the type).
- The 249 other expansions are base errors that the tip fixes. Most are juxtaposition: hex's
  `$($len:expr)+` with `1 2 3` gives three impls with rustc and the tip, one with base; the
  same shape occurs in wasm-bindgen `vectors!`, time `delegate_providers!`, num-traits,
  rusqlite and serde `atomic_impl!`. bigdecimal 0.4.10 `impl_parsing_test!(from-float f32)`
  under `($t:ty)` then `(from-float $t:ty)`: base took the first rule with the type
  `from-float f32`, while the tip and rustc (all four editions; the reduced call compiles) take
  the second.

## Target 3: proofs

### Old way fails

At base, the corpus test `local_macro_calls_take_the_rule_rustc_takes_in_every_edition`
(`tests/data/macro_rules_oracle.txt`: 8850 calls that compile in at least one edition, the
round-11 cases of `exprfuzz`, `exprfuzz2`, `castfuzz`, `stmtfuzz` and `attack4`, the new
families of `fuzz12.py` and every token at the start of each fragment) gives 680 wrong rules
(rustc labels refined by compiling): 7459 calls agree, 711 are declined. At 1af90bb the test
fails with the list of wrong calls, the first ones `JT m!([T] @ y): One, rustc Two Two Two Two`
and `JQ m!(Foo::<A, B> { x, .. } #[a]): One, rustc Two Two Two Two`.

`a_fragment_ends_where_rustc_ends_it_or_the_call_is_not_expanded` at 1af90bb:
`assertion left == right failed: m!(a b)`, `left: ["One"]`, `right: ["Two"]`.

Every earlier wrong-rule test (V4 and r10-na-2: `a_fragment_cut_short_does_not_select_a_later_rule`,
`generic_arguments_of_a_cast_or_a_qualified_path_do_not_end_an_expr_or_a_pat`; r11-na-1 to 4)
still passes. `check_rules` now accepts rustc's rule or a decline, and each test pins the exact
list of declined calls:

| test | declined at tip |
| --- | --- |
| r11-na-1 `the_return_type_of_a_closure_does_not_end_an_expr` | `async move \|\| -> Pair<A, B> { x }` |
| r11-na-2 `a_qualified_path_after_a_mut_borrow_a_raw_borrow_or_a_label_does_not_end_an_expr` | `break 'a <T as Tr<A, B>>::C` |
| r11-na-3 `a_stmt_fragment_reads_let_types_and_items_as_rustc_does` | 29 calls: items, `#[cfg(x)] let`, `const { .. }`, `unsafe { .. }` |
| r11-na-4 `the_type_after_as_ends_at_an_operator_after_a_whole_type` | none |
| r10-na-2 `generic_arguments_of_a_cast_or_a_qualified_path_do_not_end_an_expr_or_a_pat` | 4 `pat` calls with `\|` at the top or a range pattern |

`m!(f = |a, b| a)` was declined by base; rustc takes `One` in all four editions, and the tip
now expands it so.

### New way holds

- Corpus test at tip: 0 wrong, 7250 expanded, 1600 declined (pinned).
- 30 fresh seeds of `fuzz12.py` (101 to 130, 400 calls each, families E, X, S, T, P, Q, A, G,
  JE, JT, JH, JP, JQ, JS, TE, TP, VI, VG, RE, RT), rustc 1.98 in four editions:

| binary | wrong rule | agree | declined | rustc invalid | decline rate of valid calls |
| --- | --- | --- | --- | --- | --- |
| base | 2319 (65 to 92 per seed) | 7872 | 468 | 1341 | 4.4% |
| tip | 0 (0 in every seed) | 6737 | 3922 | 1341 | 36.8% |

The fuzz families aim at ambiguous ends, so their decline rate is far above real code's 0.05%.

- Real code (scratch `realoracle.py`): every call of a local macro in the registry, reth and
  stateless sources, 25657 distinct calls, expanded by rustc `-Zunpretty=expanded --test`
  with `cfg(all())` in the edition of each crate, compared with the generated items. Run on
  base and an earlier tip build: both disagree on the same 4 calls with identical items
  (xattr `platforms!` and crossbeam-utils `impl_consume!` under `cfg`, time `well_known!`
  printed as `Iso8601::<..>` against rustc's `Iso8601<..>`, and an edition-2024 crate's
  `loop_modules!`), so no rule choice differs. The tip differs from that build on 5 registry
  calls only: bigdecimal's 4 (checked with rustc above) and one evm2 call with `r#return`,
  which the tip expands as base does.

### Real-code impact

- `--format json item-diff C~1 C` for the last 60 first-parent commits of reth and stateless:
  120 outputs, byte-identical between base and tip (the stateless root commit fails on both
  with `unknown revision`).
- Frozen scorers with `--check`: counters and scores unchanged (see the final run), so no
  truth changed.

## Target 4: a declined call is safe for every consumer

`Builder::macro_call` (`src/outline.rs`) returns before it pushes anything when `expand`
returns `None`, so a declined call only leaves `Outline::generated` without its items:

- `defs`, `refs` and `symbols` read `Outline::items`, the written items, and the symbol tree
  and name filters are built from them only. A decline changes none of them.
- `item-diff` compares written and generated items. A declined call on both sides gives no
  items on either side; a call that is declined on one side only lists the other side's items
  as added or removed, the same as a call whose rules do not match, which base already did.
- The "may now be macro-generated" hint (`query.rs`, `macros_changed`) is set from file-level
  macro calls and macro definitions, not from expansions, and is shown for removed written
  items. A decline does not change it, and a removed item that a declined call now generates
  still carries the hint.

## Final run

At tip b022156, macOS:

- `cargo fmt --all --check`: clean.
- `cargo clippy --all-targets --locked -- -D warnings`: clean.
- `cargo test --locked`: 113 passed, 0 failed, 2 ignored.
- `bench/itemdiff/score.py --check`: 35 commits, precision 1.0000, recall 1.0000,
  `check passed: every commit matches the baseline ... counters unchanged`.
- `bench/queries/score.py --check`: `check passed: no score dropped by more than 0.005,
  counters unchanged`.
- `bench/queries/holdout/score.py --check`: `check passed: no hit rate dropped by more than
  0.005`.
- `python3 bench/itemdiff/test_score.py`: 7 tests, OK.

Each scorer ran with `--reth /Users/gustavo/dev/reth-28564 --stateless
/Users/gustavo/dev/stateless --bin <release build of the tip>`.

Linux, run [49070487270](https://github.com/figtracer/nanoanalyzer/actions/runs/49070487270)
(`proof/r12-na-final`, b022156 plus the workflow): all 16 jobs passed.

- suite: fmt and clippy clean, `cargo test --locked` 116 passed, 0 failed, 2 ignored.
- repro: at 1af90bb both r12-na-1 tests fail, at 3ff6159 the r12-na-2 test fails and at
  88e2046 the r12-na-3 test fails (`cargo test exit 101`); at the tip each passes
  (`cargo test exit 0`).
- matrix: all 7 columns (none, 128M, 256M, 512M, 1024M, 2048M, `-s`) pass.

## Limits kept

- The reader does not follow rustc into items, attributes or keyword statements in a `stmt`,
  into `break`, `return`, `while`, `for`, `if let` or labels in an `expr`, or into range
  patterns. Those calls are declined (`docs/design.md`, Limits).
- The edition stays unknown. Edition-dependent calls are declined, not guessed.

Scratch tools (under the round's scratch directory `r12na/`): `measure/` (fragment tracer),
`tools/analyze.py`, `tools/compare.py`, `tools/fuzz12.py` (rustc in four editions, refines
disagreements by compiling), `tools/realoracle.py`, `tools/hist.sh`.
