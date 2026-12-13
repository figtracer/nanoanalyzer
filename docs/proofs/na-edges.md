# Proofs: na-edges

Resolved call edges without a build (roadmap item 2). Branch `swarm/na-edges`, on
`origin/main` 18acec1.

| Claim | Result |
| --- | --- |
| A resolved site is exact | 54855 of 54862 resolved sites agree with rust-analyzer on 5 held-out repositories (99.987%); the lowest repository is 99.98%. The 7 that disagree are faults of the reference ([below](#disagreements)). stateless: 1929 of 1929 |
| An `external` answer is never an item of the repository | 0 of 61057 `external` sites with a SCIP occurrence on the 5 repositories; 1 of 3215 on stateless, fixed ([na-edges-1](#na-edges-1-a-const-generic-argument-answered-as-external)) |
| What is not exact is `unknown`, with a reason | recall 21% to 57% of SCIP's references to repository items (functions: 25% to 42%) on the 5 repositories, 75% (functions: 57%) on stateless; the rest is listed by reason |
| A body edit rebuilds one record | 1 facts record parsed and written, no other record: test `a_body_edit_rebuilds_exactly_one_facts_record` |
| Speed | reth (1400 `.rs` blobs): `callers` 0.55 s cold, 0.09 s warm on macOS; Linux numbers in [results](../results.md#resolved-edges) |
| Store | 6.46 MB of facts for reth, about 31 KB per commit, written only by the edge commands |

Local runs: macOS 26.5 (arm64). Linux runs: GitHub Actions `ubuntu-latest`, workflow on the
`proof/na-edges-*` branches. Oracle: rust-analyzer 1.100.1 SCIP indexes with all features,
at the revisions in `bench/compare/repos.tsv`.

`INDEX_VERSION` goes from 27 to 28: the store has a new space, `facts`. The outline, symbol
tree and name records did not change.

## Findings in existing code

None. The section adds modules (`facts`, `layout`, `resolve`, `edges`) and commands. The only
edits to existing code are refactors that the new code shares: `outline::use_leaves` (the
`use` tree walk, also used by `flatten_use`), `outline::on_parse_stack`, and the parse worker,
which now takes a job (`Outline` or `Facts`). The existing tests and the three scorers pass
unchanged.

## na-edges-1: a const generic argument answered as external

Found by the stateless run (49113207454), in code of this section. `ArrayVec<u8,
DIGEST_RLP_LENGTH>` (`crates/zeth-mpt/src/mpt/rlp.rs:330`): a name in a generic argument
parses as a type. The type namespace has no such name, so the answer was `external`; the
name is a const of the file.

| | commit |
| --- | --- |
| test only, `a_const_generic_argument_names_the_const` | 2133b30 |
| fix | 495b62a |

```
cargo test --locked --test edges a_const_generic_argument_names_the_const
```

At 2133b30:

```
thread 'a_const_generic_argument_names_the_const' panicked at tests/edges.rs:522:5:
assertion `left == right` failed
  left: "external"
 right: "k::LEN"
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 24 filtered out
```

At 495b62a the test passes. The fix: a one-segment type path that no type of the repository
answers is looked up as a value, and a const is taken. Limit: only a const; a `static` cannot
be a generic argument. The scores of the 5 repositories did not change, and `edges.py
--check` now fails if more `external` sites than in the baseline are repository items.

## Precision and recall

```
python3 bench/compare/edges.py --repo <clone> --scip <repo>.scip --name <repo> --check
```

tokio:

```
 "external_item": 0,
 "fn_recall": 0.2453,
 "precision": 0.9998,
 "recall": 0.3457,
 "resolved": 21235,
 "right": 21230,
 "scored": 97109,
 "unknown_rate": 0.521,
edges check passed for tokio
```

The table for all five is in [results](../results.md#resolved-edges). `--check` fails under
99.5% precision, or if recall falls 0.5 points under `bench/compare/edges-baseline.json`.

How a site is scored:

- right, if the SCIP symbol at the site's line and column is defined at the place that
  nanoanalyzer names; wrong for any other symbol, a local, or a symbol of another crate;
- a dispatch (`Trait::f(..)`, or a method of a trait object) names the trait's function. It
  is right if SCIP names that function or the function of that name in an impl of the trait;
- a method call resolved to a trait impl's function is right if SCIP names the trait's
  function of that name: rust-analyzer gives the declaration for a method call;
- a file module is defined at line 1, column 1 of its file, as in SCIP;
- a resolved site with no SCIP occurrence is not scored (2123 of 56985: rust-analyzer emits
  no occurrence in some macro arguments and in files outside its crates).

### Disagreements

All 7, from `--wrong`:

| Site | nanoanalyzer | rust-analyzer | Why the reference is off |
| --- | --- | --- | --- |
| syn `tests/test_round_trip.rs:66:37`, `tests/test_unparenthesize.rs:34:37`: `test(path, ..)` | `fn test` of the file (line 74, line 42) | the `#[test]` attribute macro of `core` | a call is in the value namespace; the file declares `fn test` |
| tokio `runtime/io/registration_set.rs:207:35`, `scheduled_io.rs:692:31`: `super::super::driver` inside `#[cfg(all(test, loom))] mod loom_tests` | `runtime/io/driver.rs` | `runtime/driver.rs` | the module is disabled; the fallback counts `super` from the file, one level off. `dispatch_event`, the function called, exists only in `runtime/io/driver.rs` |
| tokio `runtime/scheduler/current_thread/mod.rs:621:22`: `CurrentThread(context)` in a `cfg`-disabled function that starts with `use scheduler::Context::CurrentThread;` | the variant `Context::CurrentThread` | the struct `CurrentThread` | the block's import shadows the struct, which has named fields and no constructor |
| tokio `runtime/task/mod.rs:646:47`: `SpawnLocation` inside `#[cfg(tokio_unstable)] mod spawn_location` | the struct of that module (line 644) | the struct of the `#[cfg(not(tokio_unstable))]` twin (line 658) | the twins have one SCIP symbol, defined in the enabled one |
| tokio `tests/fs_uring_statx.rs:168:5`: `write(&path, ..)` with `use tokio::fs::{.., write}` | `tokio::fs::write` | the `write!` macro of `core` | the file is disabled by `#![cfg(all(tokio_unstable, ..))]` |

## Callers beside sem 0.30.1

```
python3 bench/compare/callers.py --repo <copy of clone> --scip <repo>.scip --sem <sem binary>
```

ripgrep (trimmed):

```
 "functions": 100,
 "nano_entities": 213,
 "nano_entities_right": 213,
 "nano_refuted": 0,
 "nano_silent": 6,
 "nano_site_recall": 0.26699507389162563,
 "nano_undecided": 3851,
 "sem_entities": 374,
 "sem_entities_right": 371,
 "sem_silent": 1,
 "sem_site_recall": 0.46108374384236456,
 "sem_undecided": 18611,
 "truth_sites": 1015
```

Over the five repositories (500 functions, 3377 truth sites): nanoanalyzer covers 1252 sites
(37%) with 881 of 919 certain callers holding a truth site and none refuted; sem 0.30.1
covers 2373 (70%) with 1723 of 1845. The method and its caveats are in
[results](../results.md#resolved-edges).

An earlier section reported that `sem find --callers` exited 1 on every repository. The
cause is the name, not the tool: with several definitions of the name it prints the
candidates and exits 1.

```
$ sem find is_ignore --callers --json
{"candidates":[{"end_line":434,"file":"crates/ignore/src/lib.rs","id":"crates/ignore/src/lib.rs::impl::Match<T>::is_ignore",...}],"resolved":false}
exit 1
```

`sem find is_ignore@429 --in crates/ignore/src/lib.rs --callers --json` answers. Its certain
callers are the entities in `related`; `possible_callers` has the sites it cannot decide.

The first run of this comparison showed 608 truth sites of ripgrep that nanoanalyzer neither
resolved nor listed: calls inside macro arguments, which the parser keeps as tokens. Now the
arguments of the standard expression macros are parsed and resolved, and each `name(` and
`.name(` in any other macro is listed as `unknown: macro arguments`. 6 silent sites are left
on ripgrep. The 5 that were read are not calls: `self + &rhs`, a `use` leaf on its own line,
and `map_err(io::Error::error_message)` three times.

## Incremental cost

```
cargo test --locked --test edges a_body_edit_rebuilds_exactly_one_facts_record
```

```
test a_body_edit_rebuilds_exactly_one_facts_record ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 24 filtered out
```

The test builds a three-file crate and asserts the store counters: 3 facts parsed and 3
records written from an empty store (no outline, no symbol tree node); after a body edit of
one file, `facts: parsed 1, reused 2` and 1 write; the same through the CLI, whose parse runs
in a child process; and a repeated query writes nothing.

## Speed and store

reth at 76bed73 (1402 `.rs` files, 1400 distinct blobs), macOS, release build, one run each:

```
$ NANOANALYZER_COUNTERS=1 nanoanalyzer --stats callers HEAD insert_block      # empty store
facts: parsed 1400, reused 0
counters: store reads 0 (0 bytes), misses 1400, writes 1400 (6457224 bytes); git objects read 2174 (20521007 bytes); parse processes 8
        0.55 real         1.53 user         0.28 sys
$ NANOANALYZER_COUNTERS=1 nanoanalyzer --stats callers HEAD insert_block      # again
facts: parsed 0, reused 1400
counters: store reads 1400 (6457224 bytes), misses 0, writes 0 (0 bytes); git objects read 774 (348803 bytes); parse processes 0
        0.09 real         0.05 user         0.04 sys
```

Peak RSS 63 MB cold, 48 MB warm. A warm query reads every facts record and resolves the
sites of the name; nothing resolved is stored.

Store growth: `callers` at each of `HEAD~30` .. `HEAD` (first parent, 121 commits) with one
store. The first writes 1359 records (6,202,209 bytes). The 30 steps after it write 346
records and 3.72 MB: 11.5 records and 123,845 bytes per step, about 31 KB per commit.
`index` over the same steps writes 176 MB (5.88 MB per step). The symbol tree and name
records did not change, and `index` and `item-diff` write no facts.

## Tests

`tests/edges.rs`, 25 tests on small synthetic repositories. Each resolution rule: module
trees (`mod`, `mod.rs`, inline, `#[path]`, declared in a macro's braces), `self`, `super`,
`crate`, `use` trees, renames, `pub use` chains, globs with visibility, block scopes,
workspace and renamed path dependencies, `extern crate`, associated items, variants, aliases,
trait items, declared receivers, dispatch, macro arguments. Each `unknown` reason that a
small repository can reach: local, generic parameter, qualified path, method call, macro in
scope, macro arguments, several definitions, file in no crate, module file not found, glob of
another crate, edition 2015, manifest not read, differs between crates, trait or derived
item, type alias. `src/layout.rs` has 5 unit tests of the manifest reader.

## Not done

- Method calls on receivers without a declared type, generic bounds (`T: Trait`, `x.f()`),
  deref and auto-ref, return types of calls: milestone 2. These are most of the missing
  recall.
- The macro namespace, and macro expansion. Names in a module with an item-position macro
  call stay unknown unless the module binds them.
- Module trees that a macro of another file builds (serde: 11442 sites in no crate).
- A stored resolved record. Every query resolves again from the facts; at reth's size that
  is 0.09 s.
- The `edges.py --check` is not in the `bench` workflow: it needs a SCIP index, which takes
  minutes to build per repository. The proof workflow runs it.
- reth against SCIP: not scored. rust-analyzer was still building the index of reth after 30 minutes on
  the 4-CPU runner (run 49112099860, job limit 120 minutes) when this was written. reth has
  speed and site counts only.

## Proof runs

| Run | Branch | At | What |
| --- | --- | --- | --- |
| 49114362707 | `proof/na-edges-final` | 495b62a | green, 8 jobs: fmt, clippy, tests and the item-diff scorer tests on Linux; SCIP built and `edges.py --check` passed for tokio, serde, ripgrep, axum and syn; stateless scored (1929 of 1929, no `external` item); cold and warm `callers` on all, and on reth |
| 49113207454 | `proof/na-edges-stateless` | 0c5d481 and the scorer change of a83447e | stateless against SCIP before the fix: the `external` site of na-edges-1 |
| 49112855594 | `proof/na-edges-final` | 0c5d481 | green, 8 jobs: the same checks; the speed table of the results, and the site counts of reth |
| 49112099860 | `proof/na-edges-1` | d2ae0cd | first run: suite and the 5 checks green; stateless 1928 of 1928 with 1 `external` item; the reth SCIP job was still running after 30 minutes |

The workflow clones only the repositories of `bench/compare/repos.tsv` that it scores, at
their pinned revisions. sem does not run on Linux here; the callers comparison ran on macOS
with the binary of the earlier sections (sha256 `feeae479…ebd75`).
