# Proofs: na-macros

Calls of the repository's `macro_rules!` expand where rustc's textual scope gives the macro
for certain; what they write (items, modules, imports, impls, calls) is facts and API rows.
Branch `swarm/na-macros`, rebased on `origin/main` ad41764 (code as 0c71c4d); before is
7b7b1f1. Code tip 24674f2.

Expansion is opt-in: `--macros` on the CLI, `macros` on the MCP tools. Without it the output,
cold time, store and peak RSS equal main's; the claims below are of `--macros`. Linux run
49237266916 (`proof`: suite, 16 fuzz shards in both modes, edges and callers `--check` in
both modes, speed of main, default and `--macros` in one job) and 49237266903
(`proof-na-api`: every scorer, the MCP latency check on its current baseline, `api --check`
in both modes) are green at 24674f2.

| Repository | Cold `callers`, main / default / `--macros` | Store | Cold peak RSS |
| --- | --- | --- | --- |
| syn | 0.20 / 0.20 / 1.37 s | 0.86 / 0.86 / 1.93 MB | 11.5 / 11.9 / 25.1 MB |
| tokio | 0.49 / 0.49 / 0.90 s | 1.94 / 1.94 / 2.42 MB | 22.4 / 22.7 / 29.1 MB |
| serde | 0.07 / 0.07 / 0.29 s | 0.46 / 0.46 / 0.98 MB | 9.0 / 9.3 / 20.2 MB |
| axum | 0.16 / 0.15 / 0.44 s | 0.68 / 0.68 / 1.33 MB | 11.0 / 11.2 / 18.4 MB |
| ripgrep | 0.10 / 0.10 / 0.36 s | 0.70 / 0.70 / 1.18 MB | 10.5 / 10.6 / 19.0 MB |

Median of 5 cold runs each, alternating. The default's peak RSS is 0.1 to 0.4 MB over main's
in every repository, the size of the larger binary; time and store are equal.

| Claim | Result |
| --- | --- |
| A resolved site is exact | precision on 5 repositories, before to after: tokio 0.9998 to 0.9998, serde 1.0 to 1.0, ripgrep 1.0 to 1.0, axum 1.0 to 1.0, syn 0.9998 to 0.9965. The 85 new disagreements are all syn's: SCIP has no definition of a function that a macro writes with the name of a struct ([below](#disagreements)) |
| More sites resolve | recall, before to after: tokio 0.503 to 0.519, serde 0.316 to 0.449, ripgrep 0.840 to 0.853, axum 0.668 to 0.742, syn 0.304 to 0.662. Functions only: 0.503 to 0.517, 0.379 to 0.471, 0.915 to 0.927, 0.683 to 0.828, 0.665 to 0.789 |
| Fewer sites are unknown | unknown rate, before to after: tokio 0.373 to 0.371, serde 0.479 to 0.363, ripgrep 0.179 to 0.164, axum 0.471 to 0.400, syn 0.513 to 0.244 |
| serde's `crate_root!` builds serde_core's module tree | serde "file in no crate" sites 11598 to 5527; the rest are in the `serde` crate, whose `crate_root!` has a `cfg(docsrs)` twin and stays unexpanded |
| `callers` covers more truth sites | site recall, before to after: tokio 0.794 to 0.795, serde 0.500 to 0.579, ripgrep 0.947 to 0.957, axum 0.554 to 0.637, syn 0.692 to 0.809; silent misses 9 to 7, refuted 0 to 0 |
| `context` names more callees | callee recall at 2000 tokens, before to after: axum 0.724 to 0.790, ripgrep 0.996 to 0.996, tokio 0.678 to 0.678 |
| The differential fuzzer finds no wrong certain answer | 0 wrong of 142596 certain answers on 40000 seeds (35607 valid crates); 23177 of them name a function that a macro declares (before: 0) |
| `api` misses fewer breaking changes | syn: 66 missed of 120 to 10; precision 46/48 to 108/110. 19 new extras, each a real break with no cargo-semver-checks lint: axum's `*_service` add `T: Sync` in 0.8.0 through `top_level_service_fn!`, itertools 0.13.0 drops the `DoubleEndedIterator` impls of `ConsTuples`. Precision per review: 200 of 200 |
| Warm speed | `callers` warm, macOS, before to after: syn 55 to 61 ms, tokio 81 to 86 ms, serde 46 to 50 ms, axum 53 to 57 ms, ripgrep 44 to 49 ms (+5 to +11%); Linux: 30 to 40 ms, 40 to 50 ms, 10 to 20 ms, 20 to 30 ms, 10 to 20 ms (10 ms resolution) |
| Cold speed, memory and store | still over the 10% bar after the cuts ([below](#speed-bar)). Linux cold `callers`, before, first pass, now: syn 0.17, 1.69, 1.07 s; tokio 0.34, 0.75, 0.72 s; serde 0.10, 0.61, 0.42 s; axum 0.16, 0.47, 0.45 s; ripgrep 0.12, 0.58, 0.50 s. Store (facts + api): syn 0.86, 2.52, 1.93 MB; tokio 1.94, 2.63, 2.42 MB; serde 0.46, 1.23, 0.98 MB; axum 0.68, 1.34, 1.33 MB; ripgrep 0.70, 1.35, 1.18 MB. Cold peak RSS: syn 15, 44, 24 MB; tokio 21, 52, 29 MB. MCP peak RSS (latency check): axum 42 to 53 MB, ripgrep 43 to 52 MB, unchanged by the cuts; tokio passes |

Linux runs: GitHub Actions `ubuntu-latest`, workflows `proof` and `proof-na-api` on `proof/na-macros-*`. Final runs 49219108011 (`proof`: suite, fuzz, edges and callers `--check` on 6 repositories, all green) and 49219107947 (`proof-na-api`: every scorer; red on the MCP peak-RSS check for axum and ripgrep, and on `api` until the baseline commit after f16c6f3). The Linux edges numbers equal the local ones. Local numbers: macOS 26.5, arm64, rust-analyzer SCIP indexes of `bench/compare/repos.tsv` at
the revisions there, `python3 bench/compare/edges.py` and `callers.py` with `--check`, the
baselines saved from 2244a9b. `bench/mcp/score.py` without sem. Timings: the mean of two
alternating runs of each binary, each on an empty store, then warm.

`INDEX_VERSION` goes from 36 to 38: facts format 17 has the `cfg_attr` path of a module,
format 18 the marks of `macro_rules!`, `mod` items and calls.

## What was added

| Step | Commit | Effect |
| --- | --- | --- |
| A module whose `cfg_attr` path names a file that does not exist is at its plain path | 978d64a (test), 641026e | serde_core's `#[cfg_attr(docsrs, path = "core/de/mod.rs")] pub mod de;` |
| Expansion: a call whose macro is certain in textual scope, whose expansion parses in place and keeps the call's names apart from the macro's locals, is spliced into its file; tokens from the call keep their place, tokens the macro writes have none | 28215b7 (test), ff89d37 | syn recall 0.304 to 0.662 |
| `callers.py` counts no line of a multi-line `use` as a call site | 9819795 (test), 6fef69b | axum truth sites 749 to 1024 |
| Baselines | 7665d61 | |
| The fuzzer writes `macro_rules!` that declare functions, impls and modules, directly, through another macro, from a `#[macro_use]` module, or with `cfg` twins | 86b8fe0 | |
| A call that did not expand is not tried again | 028219c (test), a5658b5 | with 2244a9b: syn rounds 8 to 5, cold 1.47 to 0.64 s, store 5.49 to 3.18 MB |
| A macro's calls of itself expand in the same round; one parse per expanded text; splices on parse stacks; surfaces once | 2244a9b | |
| Expansion is opt-in: `--macros` on the CLI, `macros` on the MCP tools, one value (`Index::macros`) checked once in `World::build`; held worlds are keyed by tree and that value | acdffc9 (test), 2467222 | without it, `edges` and `impact` output equal main's on every repository |
| The default facts carry no marks; `--macros` reads facts with marks into `macro-facts/`, beside the expanded facts | 2e3274f | default store equal to main's (syn 1216 to 1188 KB) |
| `edges.py`, `callers.py`, `api/score.py` and the fuzzer take `--macros`, with `*-macros.json` baselines | 00ae856 | |

A name that a macro's transcriber writes has no place in the file: a site that resolves to
such an item is `unknown: item written by a macro`, and a call token that the macro writes
several times is one site, `unknown: macro writes it several times` where the copies differ.

## Speed bar

Linux, `ubuntu-latest` (4 cores), cold `callers` on an empty store, run 49232477253 against
7b7b1f1 built in the same job; one run each, so about 0.05 s of noise. Each cut leaves the
`edges` output of the five repositories unchanged.

| Repository | cold before | first pass | now | store before | first pass | now | peak RSS before | now |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| syn | 0.15 s | 1.69 s | 1.07 s | 0.86 MB | 2.52 MB | 1.93 MB | 12 MB | 24 MB |
| tokio | 0.39 s | 0.75 s | 0.72 s | 1.94 MB | 2.63 MB | 2.42 MB | 22 MB | 29 MB |
| serde | 0.12 s | 0.61 s | 0.42 s | 0.46 MB | 1.23 MB | 0.98 MB | 9 MB | 20 MB |
| axum | 0.16 s | 0.47 s | 0.45 s | 0.68 MB | 1.34 MB | 1.33 MB | 11 MB | 18 MB |
| ripgrep | 0.15 s | 0.58 s | 0.50 s | 0.70 MB | 1.35 MB | 1.18 MB | 10 MB | 19 MB |

| Cut | Commit | Counters and effect |
| --- | --- | --- |
| A call and a `macro_rules!` parse alone, the host file only when the expanded text has errors; a self-call needs `name!` | 9520be3 | syn bytes parsed 13.5 to 8.7 MB, CPU 1.26 to 1.11 s (macOS) |
| Parse trees are freed where they are dropped (`--cfg no_salsa_async_drops`): `ra_ap_syntax` held the trees of 100 ms on a thread of its own | aef3806 | macOS cold peak RSS: syn 88 to 49 MB, tokio 86 to 43, serde 61 to 33, axum 53 to 30, ripgrep 71 to 29 |
| The calls that an expansion writes of other macros in scope expand in the same round | c7a0ac2 | syn rounds 5 to 2, files expanded 104 to 67, records 1.63 to 1.04 MB; serde rounds 3 to 2, records 0.77 to 0.51 MB |
| Calls expand 4 at a time over all threads, then each file | 6179d32 | macOS cold: syn 0.45 to 0.38 s; one file had 150 calls of a tt-muncher |
| One parse thread under glibc's single malloc arena | c6f9c06 | Linux syn 1.73 to 1.07 s, tokio 0.79 to 0.72 s; with 4 threads on one arena the threads waited on its lock (syn: 4 threads 1.49 s, 1 thread 1.06 s, 4 arenas 0.79 s, glibc default 0.66 s) |

The bar is not reached: an expanded file is parsed and read again, round by round, and its
facts stored again. What is left, measured:

- Only `Items` calls: store syn 2.52 to 2.07 MB, macOS cold 0.38 to 0.31 s, at function
  recall serde 0.471 to 0.462, syn 0.789 to 0.787, axum 0.828 to 0.827. Not applied.
- Arenas per thread on Linux (0.66 to 0.79 s on syn) need the arena limit at start, which
  the one-arena rule for `ulimit -v` forbids.
- tt-munchers parse each level twice (to find the next call, to check hygiene); syn's
  `spanless_eq_enum!` takes 0.2 s of CPU for 150 calls.
- The MCP peak RSS stays at 52 and 53 MB; its source is not found yet, and
  `latency-baseline.json` is not changed.

## Findings

Each has a test-only commit that fails and a fix commit.

### na-macros-1: a module with a `cfg_attr` path in no crate

Existing code (`src/facts.rs`, `src/resolve.rs`). A `#[cfg_attr(c, path = "f")]` made the
module's file unreadable, so serde_core's modules were in no crate.

Test `a_module_with_a_cfg_attr_path_is_where_its_one_file_is`, 978d64a; fix 641026e.

```
tests/edges.rs:135
  left: "unknown: module file not found"
 right: "k::de::in_de"
```

Complete: one `cfg_attr` path is read; a module with two path attributes stays unplaced.

### na-macros-2: items, modules and calls that a macro writes

Limit of the existing code (`docs/design.md`: "Module trees that a macro builds elsewhere are
not followed"). Test `tests/macros.rs`, 28215b7; feature ff89d37. On 7b7b1f1, 5 of 9 fail:

```
a_module_tree_that_a_macro_of_another_file_declares
  left: "unknown: macro in scope"
 right: "k::de::in_de"
an_item_named_by_the_call_is_at_its_name_in_the_call
  left: "unknown: macro in scope"
 right: "k::made"
```

Tests of `tests/edges.rs` whose answers change, each now rustc's: `any! { impl P { fn go } }`
gives `P` a `go` (was `unknown`), `two!(x.b())` takes the macro in scope, not the one in a
module without `#[macro_use]`, `mk!(free)` binds `free` (no call), `dropped!(x.b())` drops
its argument (no site).

### na-macros-3: the callers scorer counts lines of a multi-line `use`

Existing code (`bench/compare/callers.py`). Only the first line of a `use` was skipped, so
`put` on the third line of axum's `pub use self::method_routing::{..}` was a silent miss.

Test `UseLines` in `bench/compare/test_edges.py`, 9819795; fix 6fef69b.

```
AttributeError: module 'callers' has no attribute 'use_lines'
```

### na-macros-4: a call that did not expand is tried again

New code (ff89d37). The marks of calls that did not expand were dropped only in the round that
tried them; the next round read the file's text again and tried them again, up to 8 rounds.

Test `a_call_that_does_not_expand_is_not_tried_again_in_later_rounds`, 028219c; fix a5658b5.

```
tests/macros.rs
  left: 7
 right: 5
```

## Disagreements

The 85 new syn sites are `token::Paren`, `token::Bracket`, `token::Brace` and
`token::Underscore` as values or calls. `define_delimiters!` writes `pub struct $name` and
`pub fn $name`, both named by one token of the call; nanoanalyzer answers that token
(`src/token.rs:811:30`), the definition of both. SCIP has no definition occurrence for the
function (`token/Paren().` has none), so no answer at it can agree.

`callers` on tokio: 22 more caller entities with no truth site, all in `#[tokio::test]` bodies
of `tokio/tests/udp.rs`, where SCIP records no occurrence; none is refuted.

## Limits

- Cold runs and the store grow with the code that macros write. A file with an expanded call
  has a second set of facts, of its expanded text, per round, and one surface. syn writes
  most of its syntax tree through macros: its expanded texts are 4 times its own.
- serde's `crate_root!` in the `serde` crate has a `#[cfg(docsrs)]` twin from a module: it
  is not certain, so it does not expand.
- A call by path (`$crate::m!`, `crate::m!`) and a `#[macro_export]` macro of another crate do
  not expand. Nor a call whose fragments include `item`, `block`, `stmt`, `vis` or `lifetime`
  where the expander declines.
- An item whose name the macro writes (`fn new` in the transcriber) has no place in a file:
  a site that names it is `unknown`.

- stateless (no `--check`): function recall 0.7563 at 7b7b1f1 and 0.7595 at the tip on the
  same SCIP (run 49229599384), so the drop from 0.786 at ec7b4b2 is not from this branch. `use`
  rows resolved 270 to 240: the base listed some use sites twice; unique resolved use sites
  205 to 214.

## Rejected

- Marks in every facts record: only expansion reads them, and they made the default store
  1.5 to 2.5% larger than main's (tokio 4116 against 4056 KB).
- Expansion on by default: its cold cost is 1.5 to 7 times main's ([speed bar](#speed-bar)).

- Storing only the last round's facts: the next round's calls are decided from each round's
  facts of every file, so a warm run would read every text.
