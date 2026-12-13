# Proofs: r11-na

Round-11 verification of nanoanalyzer: the edition used to parse, silent kinds of change in
`item-diff`, a wider independent oracle, attacks on the fragment reader of r10-na-2, and the
final run. Branch `swarm/r11-na`, from `origin/main` 3da4afd. All local runs use the target
directory and stores of this round only.

Local runs: macOS 26.5.1 (arm64), rustc 1.98.0. Linux run: GitHub Actions, workflow
`.github/workflows/proof.yml` on `proof/r11-na-final` (tip 850bdb8 plus the workflow): suite,
the five test-only commits failing and the tip passing, and the matrix in its 7 columns.

Words used below: *base* is 3da4afd, *tip* is the tip of this branch.

## Findings

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| r11-na-1 | in an `expr` fragment, the `<` of a closure's return type is read as a comparison, so the commas inside it end the fragment | `the_return_type_of_a_closure_does_not_end_an_expr` | 67719c9 | 3628ae1 |
| r11-na-2 | a qualified path after `&mut`, `&raw const`, `&raw mut` or `break 'label` is read as a comparison | `a_qualified_path_after_a_mut_borrow_a_raw_borrow_or_a_label_does_not_end_an_expr` | 256d7d0 | 3ecda39 |
| r11-na-3 | a `stmt` fragment is read as an `expr`, so the generic arguments of a `let` type or of an item end it | `a_stmt_fragment_reads_let_types_and_items_as_rustc_does` | 3970289 | e47687b |
| r11-na-4 | the type after `as` takes the operators that follow a whole type, so `x as u8 & y < z, w` keeps going past the comma | `the_type_after_as_ends_at_an_operator_after_a_whole_type` | ba43af7 | 028190b |
| r11-na-5 | an item moved between two containers with the same path (two impls of one type, `#[cfg]` variants of a module or trait, extern blocks with another ABI or `#[link]`) is not reported | `an_item_moved_to_another_container_of_the_same_path_is_a_change` | 48a4a5f | 850bdb8 |

Each fix changes stored records or what is compared, so `INDEX_VERSION` goes from 9 to 10
(r11-na-1), 11 (r11-na-2), 12 (r11-na-3), 13 (r11-na-4) and 14 (r11-na-5), now
`14-ra_ap_syntax-0.0.370-e2021`. The outline `FORMAT` stays 5: no field was added.

r11-na-1 to 4 make a call match the wrong `macro_rules!` rule, so `item-diff` lists an item
rustc never defines and misses the one it does (the impact of r10-na-2). The rule rustc takes
was decided by rustc itself for every case (scratch tool `attackf.py`: each case is compiled
with `rustc --edition 2021` and a macro whose rules define `One` or `Two`).

All test-only commits were run with the same command, on the commit itself:
`cargo test --locked --test itemdiff <test>`.

### r11-na-1: closure return types in an `expr`

Defect: `m!(|x| -> Pair<A, B> { x })` with rules `($e:expr) => One` and
`($a:expr, $b:expr) => Two`: rustc takes `One`, base took `Two`.

Test-only commit 67719c9:

```
test the_return_type_of_a_closure_does_not_end_an_expr ... FAILED
assertion `left == right` failed: m!(|x| -> Pair<A, B> { x })
  left: ["Two"]
 right: ["One"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 23 filtered out
```

Fix 3628ae1: after `->` in an `expr`, outside a cast type, the reader skips the return type
(counting `<`, `<<`, `>`, `>=`, `>>`, `>>=`) up to the block that is the body; a `,`, `;` or
`=>` at depth 0 before the body makes it refuse to expand (the call stays unexpanded, as for
`|` today). At 3628ae1: `test result: ok. 1 passed`.

### r11-na-2: qualified paths after `&mut`, `&raw` and a label

Defect: r10-na-2 read a qualified path where an operand starts, but `mut` after `&`,
`const`/`mut` after `&raw` and a label after `break` ended the operand state.
`m!(&mut <HashMap<K, V>>::new())` went to `Two`; rustc takes `One`.

Test-only commit 256d7d0:

```
test a_qualified_path_after_a_mut_borrow_a_raw_borrow_or_a_label_does_not_end_an_expr ... FAILED
assertion `left == right` failed: m!(&mut <HashMap<K, V>>::new())
  left: ["Two"]
 right: ["One"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 24 filtered out
```

Fix 3ecda39: `continues_prefix` keeps the operand state over `mut` after `&`/`&&`/`raw`,
`const` after `raw`, `raw` after `&`/`&&` when `const` or `mut` follows, and a lifetime after
`break`. The test also checks that `&raw < y, z`, `&mut x < y, z` and `&mut raw < y, z` stay
comparisons. At 3ecda39: `test result: ok. 1 passed`.

### r11-na-3: `stmt` fragments

Defect: `stmt` was read as `expr`. `m!(let x: HashMap<K, V> = y)` went to `Two`; rustc takes
`One`. Items (`fn f<A, B>() {}`, `struct S<A, B>;`, `impl<A, B> T for S<A, B> {}`, `use`,
`extern crate`, `const`, `static`, `mod q {}` and others) failed the same way.

Test-only commit 3970289 (35 `One` and 10 `Two` cases):

```
test a_stmt_fragment_reads_let_types_and_items_as_rustc_does ... FAILED
assertion `left == right` failed: m!(let x: HashMap<K, V> = y)
  left: ["Two"]
 right: ["One"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 25 filtered out
```

Fix e47687b: a `stmt` is a `let` (its pattern, a type after `:` read as a `ty`, a value after
`=` read as an `expr`), an item (it ends after its braced body or its `;`; a `const` or
`static` value is an `expr`), or an `expr`. Anything it cannot place makes it refuse to
expand. At e47687b: `test result: ok. 1 passed`.

### r11-na-4: the end of the type after `as`

Defect: after `as`, base kept the type open while tokens such as `&`, `&&`, `*`, `<` or `!`
followed, even after a whole type. In `m!(x as u8 & y < z, w)` rustc ends the type at `u8`,
so `&` is an operator and `<` a comparison, and takes `Two`; base read `<` as generic
arguments and took `One`.

Test-only commit ba43af7 (9 `One` cases such as `x as &dyn Tr<A, B>`,
`x as unsafe extern "C" fn(A, B) -> Pair<C, D>`, `x as <T as Tr<A, B>>::Out`, and 17 `Two`
cases such as `x as usize & mask < limit, y`, `x as [u8; 4] && y << z, w`, `x as ! < z, w`):

```
test the_type_after_as_ends_at_an_operator_after_a_whole_type ... FAILED
assertion `left == right` failed: m!(x as u8 & y < z, w)
  left: ["One"]
 right: ["Two"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 26 filtered out
```

Fix 028190b: `cast_step` tracks whether the type needs more tokens (after `as`, `&`, `*const`,
`dyn`, `fn`, `::` and so on) or is whole (after a path segment, a group, `!` or `_`). A whole
type continues only with `::`, the `<` or `(..)` of a path segment and `->` after `(..)`; any
other token ends it. Inside the type, `&`, `*` and `!` no longer start an operand. At 028190b:
`test result: ok. 1 passed`.

### r11-na-5: items moved between containers of one path

Defect: items paired by (container path, kind, name). Two impls of one type, the `#[cfg]`
variants of a module or trait, and extern blocks give their items the same container path, so
moving an item between them gave `# 0 files`. Such a move changes the item's bounds, the cfg
it is compiled under, or its ABI or linked library. Checked silent on base (scratch
`tools/cases3.py`, `tools/cases4.py`, 12 cases, 11 silent; the twelfth, a move into a new
impl, reported only `+ impl Foo<u8>`):

- `fn a` moved from `impl<T> Foo<T>` to `impl Foo<u8>`, or from `impl<T: Clone> Foo<T>` to
  `impl<T> Foo<T>`, or between `impl Tr for Foo<u8>` and `impl Tr for Foo<u16>`;
- a `fn`, a `type` or a `pub use` moved between `#[cfg(a)] mod m` and `#[cfg(not(a))] mod m`,
  or a `fn` between `#[cfg]` variants of a trait;
- an extern `fn` moved from `extern "C"` to `extern "system"` (at file level and in a module),
  between `#[link(name = "a")]` and `#[link(name = "b")]` blocks, or between `#[cfg]` blocks.

Test-only commit 48a4a5f (10 move cases plus 2 no-change checks):

```
test an_item_moved_to_another_container_of_the_same_path_is_a_change ... FAILED
assertion `left == right` failed: impl<T> Foo<T> {
  left: []
 right: ["-Foo<T>::a", "+Foo<u8>::a"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 27 filtered out
```

Fix 850bdb8:

- An item of an extern block has the block's header (`extern "C"`, `unsafe extern "C"`) at
  the start of its signature, and its attribute hash covers the block's attributes. A move to
  another ABI is a `[signature]` change, to another `#[link]` an `[attrs]` change.
- `item-diff` pairs by depth. An item's key also holds the id of its container: the id of the
  container it paired with, or, for one that did not pair, an id for (parent id, kind, name,
  signature, attributes), so items of two identical `impl Foo {}` blocks still pair (an impl
  split or merge is not a move). The container of a written item is the innermost `mod`,
  `impl` or `trait` around its span; for macro-generated items, the preceding generated
  container of the same call one level up, else the written container around the call.
- `use` edges take the container id of their `use` item the same way.

At 850bdb8: `test result: ok. 1 passed`. `docs/design.md` (Limits) and `docs/cli.md` describe
the rule.

Noise checks (scratch `tools/cases5.py`, tip): swapping two impls of one type, swapping
`#[cfg]` module variants that hold `use` items, swapping impls inside a module, reordering
macro calls that generate impls, reordering or reformatting an extern block, and moving an
item between two identical `impl Foo` blocks all give `# 0 files`; merging two identical impls
gives only `- impl Foo`; a doc added to an impl gives only `~ impl Foo [attrs]`; a body change
in one of two trait impls gives one `~`.

Cost: an item that moves out of an impl that is removed, into another impl of the same type,
is now a removal and an addition instead of a change. On the whole history (root commit to
HEAD, one `item-diff`): reth 4570 changed items become 4558, with 13 more removals and 13 more
additions (for example `TableDiffResult::try_push_discrepancy`, which moved from the removed
`impl<T> TableDiffResult<T> where ..., T::Value: PartialEq` into `impl TableDiffResult`);
stateless is identical (559 added, 8 removed, 28 changed, 5 moved). The independent oracle of
target 3 keys methods by their full impl header, so it agrees with the new output on these.

Complete: every container that shares a path with another is covered by the container id;
items inside function bodies are not compared by `item-diff`, as before.

## Target 1: the edition

ra_ap_parser 0.0.370 reads three things by edition: `gen` is a keyword from 2024, `#"` and
`##` are reserved (an error token) from 2024, and `k#` is split only before 2021 (so 2021 and
2024 agree). `dyn` is contextual only before 2018.

Driver: a copy of the crate with `EDITION = 2024` (scratch `ed/`) compared parse trees and
outlines of the same blobs under both editions.

| input | blobs | tree differs | outline differs | parse errors |
| --- | --- | --- | --- | --- |
| reth HEAD 76bed73 | 1402 | 0 | 0 | 0 |
| stateless HEAD 7df3897 | 48 | 0 | 0 | 0 |
| every `.rs` blob in reth history | 5899 | 0 | 0 | - |
| every `.rs` blob in stateless history | 170 | 0 | 0 | - |

Constructs checked one by one, the same under both editions: async closures, let chains,
`use<..>` bounds, `unsafe extern` blocks with `safe fn` and `safe static`, raw lifetimes
`'r#a`, `r#gen`, C strings, `&raw const`/`&raw mut`, `#[unsafe(no_mangle)]`, `!` as a type,
`k#` prefixes. They differ only in:

- `gen {}`, `async gen {}`, `gen move {}` blocks and `gen fn` (unstable): e2021 keeps every
  item; a `gen` block in a body only changes the identifier set, and `gen fn` keeps `gen` out
  of the signature as other tokens.
- `#"x"#` and `##` inside macro input: rustc 2024 rejects them; e2021 splits them into `#`
  tokens and keeps more items (e2024 lost `fn b` after one).
- items named `gen` (the r10-na-3 fix).

Result: parsing 2024 code as 2021 loses nothing that stable rustc accepts. Per-crate editions
from `Cargo.toml` are not needed.

## Target 2: other silent kinds

Scratch `tools/pairs.py` runs `item-diff` on an old and a new `src/lib.rs`. 63 single-kind
edits (`tools/cases2.py`): `extern crate` added, aliased, made `pub`, given `#[macro_use]` or
added in a module; `#[macro_export]` added; an impl's attribute, inner attribute, `unsafe`,
`default`, negative (`!Send`) or `const`; an extern block's ABI, `unsafe`, `#[link]`, inner
attribute (each also inside a module), `safe fn`, `static mut`, an attribute on an extern fn,
an extern block in a fn; file and module inner attributes and inner docs; `#[path]` on a `mod`
declaration added or changed; `mod foo;` turned into an inline module (empty or not) and back;
module visibility, `unsafe mod`; `unsafe` and `auto` traits; parameter attributes, fn ABI and
safety; field and tuple field visibility; where clauses; attributes on macro calls (file
level, module, impl); `use` visibility in a module and in a fn; associated type and const
defaults; `const fn`, `async fn`; `global_asm!`. All 63 are reported on base and tip except
`use_empty_group` (rejected below). The container cases found while doing this are r11-na-5.

## Target 3: wider oracle

The oracle of round 10 (scratch `oracle/oracle2.py`, a Python lexer that keys items by full
path, with impls keyed by their whole header) ran over first-parent commits with `.rs`
changes, seed 11: reth 100, stateless 38 (all of its first-parent commits with `.rs`
changes), and a third and fourth repository cloned into scratch, dtolnay/anyhow (d31ea48) and
rust-lang/log (38d4dd4), 30 each.

| repo | commits | agree | edges agree | oracle only | na only | unmapped |
| --- | --- | --- | --- | --- | --- | --- |
| reth, base | 100 | 3792 | 2060 | 147 | 0 | 4 |
| reth, tip | 100 | 3794 | 2060 | 145 | 0 | 4 |
| stateless, base and tip | 38 | 949 | 165 | 20 | 0 | 0 |
| anyhow, base and tip | 30 | 186 | 115 | 1 | 0 | 0 |
| log, base and tip | 30 | 205 | 14 | 28 | 2 | 0 |

Every disagreement is explained:

- *Impl header changes* (most of reth's and stateless's `oracle only`): the oracle keys an impl
  by its whole header, so a changed header is a removal and an addition of the impl and all
  its items; `item-diff` reports `~ impl ... [signature]` and pairs the items. Checked for
  every such impl (scratch `oracle/implcheck.py`): reth 64e622584f 6/6, 96d93d7a30 1/1,
  3872d68a24 8/8, 9d1638f328 130/130, stateless a47f13bc05 16/16 are reported by `item-diff`.
- *Module granularity*: an `extern crate` in an added module (anyhow 55343b9d6c, log
  5fac11ad3b), and a `proptest!` call in `mod tests` that `item-diff` reports as
  `~ mod tests [body]` (3fa8556452, bd494fb575).
- stateless edc6685645 moves structs into a local macro whose expansion is the same;
  `item-diff` expands it and reports no change, the oracle does not expand.
- log e498e82d37 and b366b470a1 are rustfmt layout changes only (scratch `oracle/fmtcheck.py`).
  The two `na only` (`trait Fill`, `Slot::fill`, `[attrs]`) come from a trailing space removed
  from `/// ` doc lines there (rejected below).
- log 605cf5a1cd: the oracle mis-splits an old `thread_local!(..)` without a `;`.
- reth 1690275500 (`unmapped`, 4): file-level `cfg_if::cfg_if!` replaced by
  `std::cfg_select!`; `item-diff` reports the toplevel change, the oracle has no span for it.
- Base to tip on reth: two fewer `oracle only`. In 3872d68a24 `launch_node` moved from
  `impl EngineNodeLauncher` to the new `impl<B> EngineNodeLauncher<B>`; tip reports the
  removal and addition, as the oracle does. In 9d1638f328 tip pairs
  `<EthApiError as From<JsInspectorError>>::from` with itself; base paired it with the
  `from` of the removed `From<EVMError<..>>` impl. Both are r11-na-5 at work.

## Target 4: attacks on the fragment reader

Every case is decided by rustc (`attackf.py`). Hand-written attacks after the fixes: generic
arguments after `as` in nested macros, turbofish in `pat`, `<T as Trait>::CONST` in match arms,
closures returning generics (scratch `attack4.py` 93 agree, 6 invalid Rust; `attack4s.py` 30
agree, 8 invalid; `attack4s2.py` 31 agree, 4 invalid; cast list 25 agree, 1 invalid; closure
list 28 agree, 3 invalid). On base, the same lists gave 8, 16 and 13 wrong rules and 7
unexpanded calls; these are r11-na-1 to 4.

Random fuzzing at 028190b (the expander has not changed since), 300 calls per seed:

| fuzzer | seeds | agree | invalid Rust | not expanded | wrong rule |
| --- | --- | --- | --- | --- | --- |
| r10 `exprfuzz.py` | 11-16 | 1587 | 80 | 133 | 0 |
| `exprfuzz2.py` | 21-25 | 1279 | 83 | 138 | 0 |
| `castfuzz.py` | 41-44 | 713 | 328 | 159 | 0 |
| `stmtfuzz.py` | 31-33 | 778 | 79 | 43 | 0 |
| total | 18 seeds | 4357 | 570 | 473 | 0 |

Of the 473 calls not expanded, 468 contain `|` (the documented refusal for closures and
or-patterns in an `expr`). The other 5 chain two casts with a qualified path after a `<`
(`x as T as u8 < <T as Tr<A, B>>::C >> y, w`): the reader refuses rather than guess, and base
refused them too. On base, seeds 21 and 22 of `exprfuzz2.py` gave 17 and 15 wrong rules,
`castfuzz.py` seeds 41 and 42 gave 16 each, and `stmtfuzz.py` seeds 31 and 32 gave 34 and 33.

## Final run

At tip 850bdb8, macOS:

- `cargo fmt --all --check`: clean.
- `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`: clean.
- `cargo test --locked`: 9 test binaries, 109 passed, 0 failed, 2 ignored.
- `cargo test --locked --release --test matrix -- --ignored`: `input_contract_matrix ... ok`.
- `bench/itemdiff/score.py --check`: 35 commits, precision 1.0000, recall 1.0000,
  `check passed`, counters unchanged.
- `bench/queries/score.py --check`: `check passed: no score dropped by more than 0.005,
  counters unchanged`.
- `bench/queries/holdout/score.py --check`: `check passed`.
- `python3 bench/itemdiff/test_score.py`: 7 tests, OK.

Each scorer ran with `--reth /Users/gustavo/dev/reth-28564 --stateless
/Users/gustavo/dev/stateless --bin <release build of the tip>`.

Linux, run [49064984869](https://github.com/figtracer/nanoanalyzer/actions/runs/49064984869)
(`proof/r11-na-final`, 850bdb8 plus the workflow): every job passed.

- suite: fmt and clippy clean, `cargo test --locked` 9 test binaries, 112 passed, 0 failed,
  2 ignored (the index tests have 3 Linux-only cases).
- repro: at 67719c9, 256d7d0, 3970289, ba43af7 and 48a4a5f each test fails
  (`cargo test exit 101`, with `left: ["Two"]`, `left: ["Two"]`, `left: ["Two"]`,
  `left: ["One"]` and `left: []`); at the tip each passes (`cargo test exit 0`).
- matrix: all 7 columns (none, 128M, 256M, 512M, 1024M, 2048M, `-s`) pass.

## Rejected

- *`use a::{};` to `use b::{};`.* An empty use group imports nothing and gives no edge, so
  `item-diff` reports nothing. Nothing is compiled differently.
- *Trailing space in a `/// ` doc line.* Removing it changes the doc token, so `item-diff`
  reports `[attrs]` (log e498e82d37). rustdoc output is the same; the report is extra, not
  missing, and doc tokens are hashed as written by design.
- *`gen` blocks and `gen fn`.* Unstable; parsing as 2021 keeps the items and only affects
  identifiers or a signature's other tokens.
- *`#"` and `##` in macro input.* Reserved in 2024 and rejected by rustc there.
- *Per-crate editions.* No stable construct parses differently (target 1).
