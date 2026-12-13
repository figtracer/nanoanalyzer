# Proofs: r16-na

Round-16 verification of nanoanalyzer, the last round on the `macro_rules!` expander: the
transcriber side (tokens that touch in the expansion, repetitions, separators, `$crate`), the
attribution of generated items, and the pairing of generated items in `item-diff`. Branch
`swarm/r16-na`, from `origin/main` 3ee87f0, then rebased on 3b34156 (na-accuracy, which does
not change `src/expand.rs`). All local runs use this round's target directory and stores only.

Local runs: macOS 26.5 (arm64), rustc 1.98.0. Linux run: GitHub Actions, workflow
`.github/workflows/proof.yml` on `proof/r16-na-final` (the tip plus the workflow and the
fuzzers), run 49101851904; see "Linux proof" below.

Terms: *base* is the code before this round and *tip* is the code after the last fix. A call
is *declined* when it does not expand. rustc 1.98 decides every case in editions 2015, 2018,
2021 and 2024: a module that does not compile in an edition is invalid there, and the items
of the others come from `RUSTC_BOOTSTRAP=1 rustc -Zunpretty=expanded`. Every rustc call has
an 8 s KILL deadline, at most 2 run at once locally, and the fuzz campaigns run on Actions
under `ulimit -v 6291456`.

## Findings

| id | defect | test (itemdiff) | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| r16-na-1 | the expansion is written as text and parsed again, and two tokens from different places (a binding, a token of the transcriber, a separator, two iterations) were written with nothing between them. rustc never joins such tokens. `/` and `*` made a comment that hid the items up to the next `*/`: nanoanalyzer listed `A`, `One` where rustc defines `A`, `Hidden`, `B`, `One`. `r` and a string made a raw string that ends at another quote, so text of the string became items (`Evil`) that rustc does not define. Two names made one name, and a name with a character outside ASCII lost its start (`struct$n` with `℘`). | `tokens_from_different_places_of_a_transcriber_stay_apart` | 93ebd48 | e01f330 |
| r16-na-2 | a binding kept the space that came after its last token in the call, also before a token of the transcriber. `fn $n()` gave `fn a ()` for `m!(a => 1)` and `fn a()` for `m!(a=>1)`; `Vec<$t>` gave `Vec<u8 >` for `m!(u8 , a)`. So a layout edit of a call was reported as a signature change of its items (and an impl, which is named by its text, as a removal and an addition), and the signature was not the one of the same item written by hand. | `the_layout_of_a_call_is_not_in_the_signatures_of_its_items` | 05e2dcc | f09df37 |
| r16-na-3 | a number and a `.` from different places were joined: `1.` and `x` gave `1.x` (the tokens `1` `.` `x`), `1`, `.` and `5` gave `1.5`. With a space after `1.` in the call the text was `1. x`, so a layout edit of a call was reported as a body change. Found by the layout mutation of `fuzz16.py` after the first two fixes (seeds 17, 1624, 1626). | `a_number_and_a_dot_from_different_places_stay_apart` | c6db5f7 | 2aac47b |

Commit 19973c3 is a refactor (an enum for the two states of the space after a binding) and
dc4c352 updates `docs/design.md`. `INDEX_VERSION` is 27, because stored outlines hold the
generated items.

## Reproduction

Each test fails at its test-only commit and passes at the tip (local output; the Linux run
repeats it).

r16-na-1, at 93ebd48 (cf34cf4 before the rebase):

```
assertion `left == right` failed: $a$b
  left: ["A", "One"]
 right: ["A", "Hidden", "B", "One"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 47 filtered out
```

The source is `macro_rules! m { ($a:tt, $b:tt) => { pub struct A; const _: &str =
stringify!($a$b); pub struct Hidden; const _: &str = stringify!($b$a); pub struct B; }; }`
with `m!(/, *);`. rustc 1.98 compiles it in the four editions and defines `Hidden`.

r16-na-2, at 05e2dcc:

```
assertion `left == right` failed: pub trait Tr { fn get() -> u8; }
  left: [("impl Tr for Vec<u8>", "impl Tr for Vec<u8>"), ("<Vec<u8> as Tr>::get", "fn get() -> u8"), ("impl S", "impl S"), ("S::a", "pub fn a (&self) -> Vec<u8>")]
 right: [("impl Tr for Vec<u8>", "impl Tr for Vec<u8>"), ("<Vec<u8> as Tr>::get", "fn get() -> u8"), ("impl S", "impl S"), ("S::a", "pub fn a(&self) -> Vec<u8>")]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 48 filtered out
```

On the base binary, the edit `m!(u8, a => 1)` to `m!(u8 , a=>1)` gives `~ impl Tr for
Vec<u8 > [signature]` and `~ fn S::a [signature]`. Real code: reth
`crates/concurrency/src/sync/iter.rs` calls `from_parallel!([TItem] TItem => Vec<TItem>)`,
and the base lists `impl<TItem> FromParallelIterator<TItem > for Vec<TItem> where Self:
FromIterator<TItem >, TItem : Send`. The tip lists `impl<TItem>
FromParallelIterator<TItem> for Vec<TItem> where Self: FromIterator<TItem>, TItem: Send`.

r16-na-3, at c6db5f7:

```
assertion `left == right` failed: m!(1., x);
  left: ["~f s=false b=true a=false"]
 right: []
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 49 filtered out
```

At the tip `cargo test --locked --test itemdiff` gives `50 passed; 0 failed; 1 ignored`.

## Why the fixes are complete

- r16-na-1 and r16-na-3. Every token of an expansion goes through one function, `emit`. It
  writes a space where the lexer would read the joined text in another way: two words (a
  name, keyword, number, or a quote or `#`, which start and end literals, lifetimes and raw
  ones; every character outside ASCII counts as a word), `/` before `/` or `*`, a `.` after a
  number, and a word or a `.` after a number that ends with `.`. The other joins are
  operators. rust-analyzer's lexer gives the parser one character for each, so they are the
  same tokens with or without a space. A nested macro call in an expansion, where the number
  of token trees could count, is not expanded.
- r16-na-2. The space after the last token of a binding is now a state of the text
  (`Gap::Space`), not a part of it. Only another binding writes it. A token of the
  transcriber, a separator and a group delimiter clear it. So `$($t)*` keeps the layout that
  the tokens have in the call, as written code does, and the layout around a fragment has no
  effect.
- The layout mutations of `fuzz16.py` (a space before each comma of a call, or no space
  around `:`, `;` and `=`) must give no change: 0 of the mutated modules do at the tip.

## Clean attacks

- New fuzzer (scratch `tools/fuzz16.py`, also `.github/proof/fuzz16.py` on the proof
  branch). Each case is a module with a macro and one or two calls. The transcriber is random:
  bindings and transcriber tokens that touch (mostly in `stringify!`, with marker items around
  them so that a comment or a string that opens shows as a missing or an added item),
  repetitions at the right depth, too shallow and too deep, separators of every kind, `$crate`,
  nested `macro_rules!`, and items of every kind with names from literals and from bindings.
  Calls sit in a module, an inner module, an `impl`, a `trait`, an extern block, with
  attributes, and next to decoy definitions of the same name in bodies. A case is `WRONG` if
  kind and qualified name of the generated items differ from rustc's in an edition where the
  module compiles, `NAME` if only white space in a name differs, `SIG` if only a signature
  does. With `--diff`, each module gets one edit, and `item-diff` of the calls must be the
  `item-diff` of rustc's expansion of both sides (`DIFF` if not); a layout edit must give no
  change. Results on 40 seeds are in "Linux proof". Locally, seeds 16-22, 1624 and 1626 (3600
  modules): base 2 WRONG, 25 NAME, 409 SIG, 18 DIFF; tip 0 of each.
- `fuzz15.py` of round 15 on new seeds: locally 1563 and 1564, base and tip the same (308
  agree, 80 declined, 412 invalid, 0 wrong). `deffuzz.py` of round 14, seed 2311, 500
  definitions: base and tip the same (227 accepted and expanded, 273 rejected and declined).
- The round-12 corpus test `local_macro_calls_take_the_rule_rustc_takes_in_every_edition`
  passes unchanged: 7250 calls expand, 1600 are declined.
- Real code (`tools/realoracle.py`, every call of a local macro in reth and stateless, 147
  distinct cases, 206 calls): base and tip both 201 calls with rustc's items, 5 declined, 0
  wrong. The oracle now compares names and signatures too: of 441 generated items, 13 differ
  from rustc's text on the base and 3 at the tip. The 10 that the tip corrects are r16-na-2
  (reth `iter.rs`). The 3 left are `const N : usize` in rustc's pretty-printed text against
  `const N: usize` in the source; nanoanalyzer has the source form.
- `--format json item-diff C~1 C` over the last 60 first-parent commits of reth and of
  stateless (119 diffs, one commit has no parent in the clone; 5455 changes): 118 are
  byte-identical between base and tip, the `stats` field aside. The other one is reth
  79d0f92910, which adds `iter.rs`: its 10 generated items lose the stray spaces of r16-na-2.
  This and the real-code oracle ran before the rebase (3ee87f0 against 9aa316a).
- By hand, nanoanalyzer agrees with rustc or declines: a macro defined in the body of a
  `const`, `static`, array length, enum discriminant, function or trait method and called
  outside it; pieces of a doc comment (`#` and `[doc = ..]` from two bindings); literal
  prefixes that only older editions accept (`x"s"`, `x#y`, `x'c'`); generated items in an
  `impl` or a `trait`, which get the container and the line of the call; a call replaced by
  the same item written by hand, which pairs with no change.

## Rejected

- A `#[cfg]` or another attribute on a call is not evaluated and is not part of the generated
  items. A change of it shows as a change of the call or of the item that holds it. This is
  the documented model for `cfg`; `docs/design.md` now says it for calls.
- Calls in an extern block and in a function body do not expand. This is a decline, not a
  wrong result; `docs/design.md` now names the extern block.
- `&` and `&` from two bindings are written as `&&`. The parser gets one character at a
  time, so compiling code has the same items and the same token hashes.
- Proposal of na-accuracy (ledger): list, for `defs`, the items inside a brace call of a
  macro defined in another file when the tokens parse as items. Not taken. The contract is to
  list an item only when rustc defines it in every edition, and the macro decides that, not
  the tokens: in the proposal's own data only 433 of 883 such items in tokio have a
  definition (`cfg_*!`). It is a new feature of `defs`, not a defect of the expander.

## Linux proof

Run 49101851904 on `proof/r16-na-final` (dc4c352 plus the workflow), all 16 jobs green. Jobs:
the suite (fmt, clippy, tests); each of the three tests failing at its test-only commit and
passing at the tip, and the corpus test passing; the matrix in its 7 columns; `fuzz16.py
--diff` on seeds 1601-1640, 400 modules each, and `fuzz15.py` on seeds 1563-1582, 400 calls
each, with rustc 1.98.0 in the four editions. The base is 3b34156.

fuzz16, 16000 modules:

| binary | agree (640 of them with no items) | declined (extern block) | declined (other) | rustc invalid | WRONG | NAME | SIG |
| --- | --- | --- | --- | --- | --- | --- | --- |
| base | 10744 | 595 | 847 | 3657 | 23 | 98 | 1863 |
| tip | 13575 | 595 | 0 | 3657 | 0 | 0 | 0 |

fuzz16 edits (`--diff`): base 8874 the same as rustc's expansion, 2818 not
expanded, 101 DIFF; tip 9390 the same, 2403 not expanded, 0 DIFF.

fuzz15, 8000 calls: base and tip both 3212 agree, 963 declined, 3825 invalid, 0 wrong.

The job fails if the tip has one WRONG, NAME, SIG or DIFF case, or if the base has no WRONG
and no SIG case. Runs 49099315045 and 49101467002 are the same campaign before the rebase:
the first, without the fix of r16-na-3, has 2 DIFF cases at the tip (seeds 1624 and 1626,
both `1.` before a name), and the second has none.

## Checks at the tip

Local, at dc4c352: `cargo fmt --all --check`, `cargo clippy --all-targets --locked -- -D
warnings` and `cargo test --locked` pass (index 33, itemdiff 50 and 1 ignored, queries 28,
source 21, synth_edits 1). `python3 bench/itemdiff/test_score.py` passes. The three scorers
with `--check` on a clone of stateless pass: item-diff precision and recall 1.0000, counters
unchanged; queries "no score dropped by more than 0.005, counters unchanged"; holdout "no hit
rate dropped by more than 0.005".

## Convergence

Defects found in the expander by round:

| round | 12 | 13 | 14 | 15 | 16 |
| --- | --- | --- | --- | --- | --- |
| defects | 3 | 7 | 4 | 5 | 3 |
| real calls with wrong items on the round's base | 0 of 25657 (with the registry) | 0 of 209 | 0 of 209 | 0 of 206 | 0 of 206 |
| real generated items that the round changed | 0 | 15 (1 declined call now expands) | 0 | 0 | 10 of 441 (white space in signatures, 1 file) |

The real calls are those of reth and stateless; the numbers of rounds 12 to 15 are from
their proof files.

Decline rate at the tip:

| corpus | calls | declined | rate |
| --- | --- | --- | --- |
| real code, reth and stateless | 206 | 5 | 2.4% |
| round-12 corpus test | 8850 | 1600 | 18.1% |
| fuzz15 (matcher side), Linux, valid cases | 4175 | 963 | 23.1% |
| fuzz16 (transcriber side), Linux, valid cases | 14170 | 595 | 4.2%, all in extern blocks |

- The count per round does not fall: 3, 7, 4, 5, 3. Each round found its defects with a new
  generator that aims at a part no earlier one covered (round 14 definitions, round 15
  definitions with their calls, round 16 transcribers). Earlier generators find nothing new:
  fuzz15 on 22 new seeds and deffuzz on 1 new seed give 0 wrong cases on base and tip.
- No round found a real call of reth or stateless with wrong items. In this round, 0 of 206
  real calls change their items (kind and name), 1 of 119 real commit diffs changes, and
  the change is white space in the signatures of 10 items. r16-na-1 and
  r16-na-3 need tokens that touch in a transcriber (`$a$b`) with `/`, `*`, a string after a
  one-letter name, or a number that ends with `.`; no real call of the two repositories has
  them.
- The 5 real declines are the same 5 calls as in rounds 14 and 15.
- So a further round with a new generator will probably find defects of the same size as
  this one (2 to 5, in code that the generator writes). The measured effect on real code
  of the 22 defects of rounds 12 to 16 is one more call expanded (15 items) and white
  space in 10 signatures. The parts no
  generator covers yet are named in `docs/design.md` Limits as declines (nested calls, calls
  in function bodies and extern blocks, `meta` fragments), so they cannot give wrong items.
