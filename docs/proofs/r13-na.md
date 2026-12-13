# Proofs: r13-na

Round-13 verification of nanoanalyzer: an attack on the round-12 claim that the
`macro_rules!` expander expands a call only where rustc's choice of rule is certain. Branch
`swarm/r13-na`, from `origin/main` 52a7ded. All local runs use this round's target directory
and stores only.

Local runs: macOS 26.5.1 (arm64), rustc 1.98.0. Linux run: GitHub Actions, workflow
`.github/workflows/proof.yml` on `proof/r13-na-final` (b581ad8 plus the workflow), run
49073987209 (all 22 jobs green): suite, the seven test-only checks failing and
the tip passing, and the matrix in its 7 columns.

Terms: *base* is 52a7ded and *tip* is 26a1440 (b581ad8 only adds docs). A call is *declined*
when it does not expand.

Every rule choice below was decided by rustc 1.98 itself, as in round 12: each case is a
module whose macro defines `One` in its first rule and `Two` (or `Three`) in the next,
expanded with `RUSTC_BOOTSTRAP=1 rustc -Zunpretty=expanded` in editions 2015, 2018, 2021 and
2024. Each disagreement is compiled alone with `rustc --emit=metadata` per edition, and an
edition where it does not compile counts as invalid.

## Findings

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| r13-na-1 | `ident`, `path` and `pat` fragments read names by `char::is_alphanumeric`, but rustc reads them by XID_Start and XID_Continue: `℘`, `℮`, `a·b`, `a‿b`, `x` with a combining tilde are names, so `m!(℘)` under `($x:ident)` took the second rule | `a_unicode_name_that_is_not_alphanumeric_is_a_name` | ab9876f | 06169ac |
| r13-na-2 | a doc comment in a call matched as one token tree; rustc matches `/// x` as `#[doc = r" x"]`, two token trees (`//! x`: three), and skips a doc comment in a matcher. A real reth call (`stage_unit_checkpoints!`, `#[doc = $d:expr]` before each name) was declined | `a_doc_comment_in_a_call_matches_as_the_attribute_rustc_reads` | 1a5701b | 4d1b466 |
| r13-na-3 | a raw lifetime `'r#a` and a `k#fn` name are one token from edition 2021 and three before; the expander read them as one token in every edition | `a_call_with_a_token_that_the_editions_lex_apart_is_not_expanded` | a7256cb | 850a074 |
| r13-na-4 | rustc glues `<-` into one token (and splits it where generic arguments open, as in `Foo<-1>`); the expander kept two | `a_left_arrow_in_a_call_is_one_token_tree` | 560d2d2 | 67257f6 |
| r13-na-5 | `#[macro_use]` on an inline module keeps its macros in scope after it; the expander used an earlier macro of the same name, and listed items rustc never defines (`A` where rustc defines `B`). A `#[macro_use] mod x;` can do the same from another file | `a_macro_use_module_extends_the_scope_of_its_macros` | d03cf2f | edad394 |
| r13-na-6 | rustc compares names (and lifetime names) in a matcher in Unicode normal form C, so `e` + U+0301 matches the literal `é`; the expander compared bytes and took the second rule | `a_name_in_a_matcher_is_compared_as_rustc_compares_names` | 676639f | 751ee34 |
| r13-na-7 | rustc tries a fragment only where the next token may start it, so an empty `vis` does not match at the end of a call or a group; the expander matched it, so `m!()` under `($v:vis)` took the first rule | `an_empty_vis_fragment_does_not_match_at_the_end_of_its_group` | 460bf30 | 26a1440 |

Each fix changes the stored generated items, so `INDEX_VERSION` goes from 17 to 18 (r13-na-1),
19, 20, 21, 22, 23 and 24 (r13-na-7), now `24-ra_ap_syntax-0.0.370-e2021`. The outline `FORMAT`
stays 5.

Effect on real output (r13-na-5, `item-diff` of a commit that adds the code of the test, run
with a private store):

```
== na-base
src/lib.rs (modified)
  + macro_rules m  macro_rules! m
  + mod inner  mod inner
  + macro_rules inner::m  macro_rules! m
  + struct A  pub struct A  (from a macro call)
  + toplevel m!  :4
# 1 files: 5 added, 0 removed, 0 changed items
== na-tip
...
  + struct B  pub struct B  (from a macro call)
```

rustc 1.98 defines `B` (and warns that the outer `m` is unused) in every edition.

## Reproduction

Each test runs alone with `cargo test --locked --test itemdiff <test>`. At each test-only
commit (local, scratch `tools/proofs.sh`):

```
== ab9876f a_unicode_name_that_is_not_alphanumeric_is_a_name
assertion `left == right` failed: $ident m!(℘)
  left: ["Two"]
 right: ["One"]
== 1a5701b a_doc_comment_in_a_call_matches_as_the_attribute_rustc_reads
assertion `left == right` failed: ($a:tt $b:tt) m!(/** x */)
  left: ["Two"]
 right: ["One"]
== a7256cb a_call_with_a_token_that_the_editions_lex_apart_is_not_expanded
assertion `left == right` failed: ($x:lifetime) m!('r#a)
  left: ["One"]
 right: []
== 560d2d2 a_left_arrow_in_a_call_is_one_token_tree
assertion `left == right` failed: ($a:tt) m!(<-)
  left: ["Two"]
 right: ["One"]
== d03cf2f a_macro_use_module_extends_the_scope_of_its_macros
assertion `left == right` failed
  left: ["A"]
 right: ["B", "a::C"]
== 676639f a_name_in_a_matcher_is_compared_as_rustc_compares_names
assertion `left == right` failed
  left: ["Two"]
 right: []
== 460bf30 an_empty_vis_fragment_does_not_match_at_the_end_of_its_group
assertion `left == right` failed: ($v:vis) m!()
  left: ["One"]
 right: ["Two"]
```

Each fix commit gives `test result: ok. 1 passed; 0 failed` for its test (06169ac, 4d1b466,
850a074, 67257f6, edad394, 751ee34, 26a1440). The Linux run repeats all fourteen checks.

## Why the fixes are complete, and their limits

- r13-na-1: `word` is the lexer's token kind (`IDENT`, or a keyword), and `rustc_lexer` is
  the lexer rustc uses, so the classes are the same. `_` starts a `pat` by its own entry.
- r13-na-2: doc comments in calls become `#`, (`!`,) `[doc = r"…"]`, with as many `#` in the
  raw string as needed. They are written back as the comment, so an item passed through
  keeps the hashes of the written item (checked in the test). A doc comment bound alone to a
  `$x:tt` and written alone is written as the whole comment, where rustc writes `#`; that
  expansion then does not parse or parses as rustc's does.
- r13-na-3: these are all the tokens that `ra_ap_parser` lexes as one token in edition 2021
  and rustc lexes as several before (`ForcedKeywordIdent`, `RawLifetime`, C strings). Guarded
  strings `#"x"#` are split as before 2024; in 2024 they do not compile.
- r13-na-4: `<-` is the one glued token of rustc that the list lacked (checked against the
  glue table: `<-`, `->`, `=>`, `..`, `...`, `..=`, `::`, comparisons, shifts and compound
  assignments). The reader splits it after a path segment, after `::` and in a method
  turbofish; a `<-` that starts a `ty` or an `expr` starts no fragment, as with rustc
  (`m!(<-1>)` takes `Two` in every edition).
- r13-na-5: macros of a `#[macro_use]` inline module move to the enclosing scope when the
  module ends; nested `#[macro_use]` modules chain. After a `#[macro_use] mod x;`, or any
  module whose attributes name `macro_use` otherwise (as `cfg_attr`), a marker stands for any
  name, so a call of a macro defined before it is not expanded. A macro that a macro call
  defines is not followed; rustc rejects one that shadows an earlier macro (E0659, checked).
- r13-na-6: the expander does not compute normal form C. A literal name that differs from a
  non-ASCII name (or the reverse) makes the call unsure, so it is not expanded. This can
  decline calls that could never match; none occur in reth or stateless.
- r13-na-7: `vis` is the only fragment that can be empty. rustc's follow set for `vis`
  (`,`, a name, a type start, an `ident`, `ty` or `path` fragment) holds only tokens that may
  start a `vis`, so in a definition rustc accepts, the only place an empty `vis` fails is the
  end of its group.

## Attacks that came up clean

- Fuzzer: scratch `tools/fuzz13.py`, the round-12 families (25% of calls) plus new ones:
  every fragment kind with Unicode names, doc comments and edition-lexed tokens inserted;
  `tt` counting with three rules; `#[doc = $d:literal]` and `#![doc = ..]` rules; doc comments
  in matchers; literal non-ASCII names; `< -` against `<-`; separators and nested repetitions
  (`$($a:ident),* ;`, `$($p:pat_param)|+ =>`, `$($a:ident $(: $b:ty)?),* $(,)?`,
  `$($k:ident => $v:expr),*`, `$($l:lifetime),+`, `$($t:ty);+`, `$($v:vis $n:ident),*`,
  `$($b:block)*` against `$($e:expr);*`); `literal` against `lifetime`, `ident` against
  `expr`. 40 seeds (901 to 940), 400 calls each, rustc in four editions:

  | build | wrong | agree | declined | rustc invalid |
  | --- | --- | --- | --- | --- |
  | base | 606 (8 to 22 per seed) | 8429 | 2291 | 4674 |
  | tip | 0 (0 in every seed) | 8786 | 2556 | 4658 |

  A first tip run, with r13-na-1 to -6 but without the lifetime part of -6, left 28 wrong
  calls, all an empty `vis` at the end of the call; that is r13-na-7.
- The round-12 corpus `tests/data/macro_rules_oracle.txt` (8850 calls): unchanged counts,
  7250 expanded and 1600 declined, 0 wrong.
- Lexing probes against rustc: `1.e3`, `1.`, `-1.`, `1u8`, `x.0.1`, `x.0.f()`, `1..2`, raw
  strings, `br".."`, `b'a'`, `'_`, `'static`, `f"s"`, `f'a'`, `c'a'`, `rb"x"`, `#"s"#`, `##`,
  `'a"x"`, `'a#b`, `$`, `~`, `<<-`, `&&=`, `->`, `<<=`, `..=.`, raw names against literal
  names (`r#foo` against `foo`): base and tip agree with rustc or rustc rejects the call.
- Macros defined by a macro call that shadow an earlier one: rustc rejects them (E0659).
- Real code (scratch `realoracle.py` of round 12, rustc's expansion indexed as code): every
  call of a local macro in reth and stateless, 150 distinct cases, 209 calls. Base: 203
  subset, 6 declined, 0 wrong. Tip: 204 subset, 5 declined, 0 wrong; the one more is reth's
  `stage_unit_checkpoints!` (r13-na-2), whose 15 items are now listed.
- `--format json item-diff C~1 C` over the last 60 first-parent commits of reth and stateless
  (119 diffs, 5455 changes): base and tip byte-identical.
- Consumers: generated items reach only `outline` and `item-diff`; `defs`, `refs` and
  `symbols` do not read them, and the "may now be macro-generated" hint depends on
  `macro_rules!` items only, so a decline changes no other output.
- `score.py --check` (item-diff, queries, holdout) on stateless and `test_score.py`: pass,
  counters unchanged.

## Rejected

- `#[cfg]` on a `macro_rules!`: a call uses the last definition before it whatever the cfg.
  nanoanalyzer evaluates no `cfg` anywhere (it lists all cfg variants of written items), so
  this is the same documented model, not a defect; design.md now says so. reth and stateless
  have no cfg-gated `macro_rules!`.
- Item names are compared as written, not in normal form C, so respelling a name in another
  Unicode form is a rename in `item-diff`. Cosmetic and very rare; documented in design.md.
- A call whose rules are ambiguous to rustc ("local ambiguity", or two complete matches at
  the end) can expand here by backtracking: rustc rejects the call, and code that does not
  compile is outside the contract.
