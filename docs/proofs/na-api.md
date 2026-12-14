# Proofs: na-api

`api <from>..<to>`, `coverage import`, and `history <item>` with a walk that reads git's
commit-graph. Branch `swarm/na-api`, from `origin/main` e938e2c. Linux proof: workflow
`.github/workflows/proof-na-api.yml` on `proof/na-api-7`, run 49207225984 at e002cbc (later
commits change docs only), all jobs green: suite, every scorer's `--check`,
edges, callers and MCP scores against SCIP on 5 repositories, cargo-semver-checks v0.52.0 on
8 crates, `bench/api/score.py --check`, `bench/history/score.py --check`,
`bench/coverage/check.py` on ripgrep, and the first `context` on reth before and after.

## Results

### api against cargo-semver-checks v0.52.0

78 release pairs of 8 crates (`bench/api/releases.tsv`; 2 regex pairs where
cargo-semver-checks exits 101 are left out). Truth: run 49198350673. Ours: run 49201520601.
A breaking change is found when we say major for its path, unknown when we say unknown.

| Crate | Pairs | Breaking (truth) | Found | Unknown | Missed | Our majors | Confirmed | Precision |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| itertools | 11 | 35 | 25 | 10 | 0 | 27 | 24 | 0.889 |
| indexmap | 12 | 7 | 6 | 1 | 0 | 4 | 4 | 1.000 |
| syn | 9 | 120 | 48 | 6 | 66 | 48 | 46 | 0.958 |
| axum | 9 | 19 | 11 | 2 | 6 | 26 | 11 | 0.423 |
| bytes | 8 | 28 | 28 | 0 | 0 | 14 | 14 | 1.000 |
| regex | 9 | 0 | 0 | 0 | 0 | 0 | 0 | |
| serde | 10 | 0 | 0 | 0 | 0 | 0 | 0 | |
| anyhow | 10 | 0 | 0 | 0 | 0 | 0 | 0 | |
| **total** | 78 | 209 | 118 | 19 | 72 | 119 | 99 | 0.832 |

Verdict per pair (major / minor / patch, ours against theirs): 78 of 78 agree. Time on the
same runner, all 78 pairs: cargo-semver-checks 467.1 s (two rustdoc builds per pair), `api`
7.81 s, 60 times less.

Each of the 111 disagreements is reviewed in `bench/api/review.tsv`:

| Class | Count | Examples |
| --- | --- | --- |
| scope | 80 | syn's items declared by `ast_struct!` and friends (66 missed: a macro we do not expand, reported as `unread`); axum's `define_rejection!` types |
| their limit | 29 | `Sync` bounds added to `Router` methods (axum, no lint); `where Self: Sized` on a trait method; a struct made a type alias of the same name (we say unknown) |
| ours, cautious | 2 | an unknown where the change is certain but needs type inference |
| our defect | 0 open | na-api-1 fixed below |

In scope (truth minus scope): 130 breaking changes, 118 found, recall 0.908. Precision per
review: 119 of 119 majors are breaking (the 20 that cargo-semver-checks does not list are its
limits above).

### history against git, and sem 0.30.1

ripgrep 3e85c6c, 26 functions (`bench/history/score.py --n 30`; 4 names not unique), 51
commits that change one of them in its file:

| Tool | Found | Missed | Extra | First call | Median call |
| --- | --- | --- | --- | --- | --- |
| nanoanalyzer, no commit-graph | 51 | 0 | 0 | 431 ms | 172 ms |
| nanoanalyzer, commit-graph with changed paths | 51 | 0 | 0 | 363 ms | 114 ms |
| sem 0.30.1 | 48 | 3 | 0 | 32 ms | 47 ms |

sem 0.30.1 misses 3 doc-comment-only changes (3ad7a0d95e twice, 6abb962f0d). It also lists
white-space-only commits (rustfmt) as `modified (cosmetic)`; those are not counted.

The walk on ripgrep, `history HEAD Searcher::search_path` (local, load 1.2 to 2.8):

| | Cold | Warm | Git objects read (warm) | Commits from |
| --- | --- | --- | --- | --- |
| No commit-graph | 0.64 s | 0.14 s | 6934 | objects: 2309 |
| Commit-graph with changed paths | 0.26 s | 0.06 s | 357 | graph: 2309; filter answered 3958, could not 24 |

First `context` of a session on reth bf41f74 (Linux, blobless clone, warm store):

| Binary | First `context` | Warm `context` p50 | First `tests` | Peak RSS |
| --- | --- | --- | --- | --- |
| e938e2c (before) | 1144 ms | 34.2 ms | 2047 ms | 404 MB |
| this branch, no commit-graph | 802 ms | 34.0 ms | 1844 ms | 404 MB |
| this branch, `commit-graph write --reachable --changed-paths` | 229 ms | 31.3 ms | 1996 ms | 402 MB |

Run 49207225984 at e002cbc, `bench/mcp/latency.py --n 20`, reth bf41f74, load 1.7 to 2.3
(run 49205186491 before na-api-7: 1369 / 920 / 276 ms). tokio first `context` in the same
run: 500 ms, e938e2c 477 ms. The first
`context` was 826 ms before the last round (eb794b5) and 1773 ms after it (run 49196262068).

### coverage against llvm-cov

| Measure | ripgrep 3e85c6c |
| --- | --- |
| `.rs` files in the report and the tree | 68 |
| Items checked (all, not a sample) | 3725, 2563 with instrumented lines |
| Items whose lines differ from the lcov lines of their span | 0 |
| Items whose lines from the llvm-cov JSON differ from the lcov | 0 |
| Per-test reports (10 grep-searcher tests, one profile each) | 44 items run; 0 differ in the tests listed |

Run 49205186491 (`bench/coverage/check.py`, baseline `bench/coverage/baseline.json`). sem
0.30.1 has no coverage command.

## Findings

Each was committed test-only first, then fixed.

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| na-api-1 | `api` took a trait whose required method names a crate type with no public path as open, so a required method added to it was major (indexmap 1.9.3) | `sealed_by_unnameable_type` (`tests/api.rs`) | c72d779 | 990c7dc |
| na-api-2 | The history walk read every commit object (and both trees of each) when the repository has a commit-graph with changed-path filters | `history_walk_reads_the_commit_graph` (`tests/source.rs`) | 9c8474c | 49a8afa |
| na-api-3 | `context` ranked a history entry by its index among the item's changes, not by its commit's place in the file's log, so an old change ranked as if it were the newest (MCP `failing_listed` on axum fell from 0.246 to 0.205, run 49203246906) | `context_history_distance_is_the_file_commit` (`tests/source.rs`) | 2358e70 | cbb482d |
| na-api-4 | A `context` with no coverage imported counted a store miss for the coverage record | `warm_calls_reuse_records_and_revisions` (`tests/mcp.rs`, from before this branch) | e938e2c (test predates the defect) | 552ed83 |
| na-api-5 | The history walk checked its file-commit limit only after a commit that changed the item, so `context` read 8 file commits, not 5, and in a blobless clone failed on an old blob (axum 9d0c417f, fc420412: the history entries became `unavailable`) | `context_history_reads_five_file_commits` (`tests/source.rs`) | 4c298da | 756e6dd |
| na-api-7 | The walk asked git's log for 8 commits of the file even when `context` reads 5, so for a file with 5 to 7 commits near the top it went down the whole repository's history (tokio first `context` 203 -> 290 ms, local; failed `latency.py --check` on Linux, runs 49205186491 and 49206113864) | `context_history_stops_after_five_file_commits` (`tests/source.rs`) | b33f208 | ad0a98b |
| na-api-6 | `history` failed as a whole at the first blob a blobless clone lacks, losing the changes it had found | `history_stops_at_a_blob_the_partial_clone_lacks` (`tests/source.rs`) | 4c298da | 756e6dd |

### na-api-1

```text
cargo test --locked --test api sealed_by_unnameable_type
panicked at tests/api.rs:242:5:
assertion `left == right` failed
  left: ["major trait-item-added k::T::g"]
 right: ["minor trait-item-added k::T::g"]
```

A trait with a required method `fn marker(&self) -> m::Marker` where `Marker` is a crate type
with no public path cannot be implemented outside the crate. The fix checks each required fn's
parameter and return types against the crate's own struct, enum, union and type definitions
(not associated types, not other crates'), and says `maybe` when a name is ambiguous, which
gives unknown, never a wrong minor. `associated_type_names_do_not_seal` keeps `type Future`
of an impl from sealing axum's `Handler`.

### na-api-2

```text
cargo test --locked --test source history_walk_reads_the_commit_graph
panicked at tests/source.rs:1204:5:
418 objects read for 202 commits
```

The fix reads parents, trees and times by graph position and asks the changed-path filter
before reading trees. It is complete because every commit the walk visits goes through
`Graph::node`, which takes the graph's answer when the commit is in it, and every
first-parent tree comparison goes through `differs`, which asks the filter first.
`history_is_the_same_with_the_commit_graph` checks that the answers do not change, and the
graph is not read in shallow clones, with grafts or replace refs, or when `core.commitGraph`
is off.

### na-api-3

```text
cargo test --locked --test source context_history_distance_is_the_file_commit
panicked at tests/source.rs:1321:5:
{"version":2,"command":"context",...,{"section":"history","distance":2,...
```

Before this branch, `context` gave a history entry the distance 2 + its commit's index in the
file's log. The new walk returns steps only; the fix records the file commit of each step and
uses it again, so the ranking is that of e938e2c.

### na-api-4

```text
cargo test --locked --test mcp warm_calls_reuse_records_and_revisions
panicked at tests/mcp.rs:994:5:
counters: store reads 0 (0 bytes), misses 1, writes 0 (0 bytes); git objects read 2 (308 bytes); parse processes 0
```

The existing test failed at c8954b6. Coverage is imported, so `of_blob` checks that the
record exists before reading it; the other reader, `of_range`, already did.

### na-api-5 and na-api-6

```text
cargo test --locked --test source -- context_history_reads_five history_stops_at
thread 'context_history_reads_five_file_commits' panicked at tests/source.rs:1358:5:
## history
  unavailable: object dd6dec6a00ca5130194ee95aab981a887b94ec5f: dd6dec6a00ca5130194ee95aab981a887b94ec5f missing
thread 'history_stops_at_a_blob_the_partial_clone_lacks' panicked at tests/source.rs:56:5:
nanoanalyzer: blob a458479fe242229c28cb2f980f27d07e56e0102a of `lib1.rs` is not in the partial clone
```

The limit is now checked before each commit of the log, so no commit past it is read. A blob
that a partial clone lacks (`NotFound` from the no-fetch outline read) ends the walk with the
steps found and says why (`stopped` in text and JSON); `context` keeps those steps and adds its
`unavailable` line as before. Other errors still fail. With both fixes the 6 axum rows of
`bench/mcp/mutants.tsv` give the same `context` entries at 2000 tokens as e938e2c, except one
history line that now says `moved from axum/src/serve/mod.rs` where e938e2c said `added`
(local, `ctxcmp` of before and after binaries).

### na-api-7

```text
cargo test --locked --test source context_history_stops_after
thread 'context_history_stops_after_five_file_commits' panicked at tests/source.rs:1415:5:
231 objects read for 6 file commits on top of 100
```

Each log request is now capped at the commits the walk may still read, so the walk never
asks for a commit it will not look at. tokio 33148bd, `bench/mcp/latency.py --n 20`, warm
store, local, before and after alternated 3 times (load 1.2 to 1.5): first `context` e938e2c
202 to 204 ms, this branch 216 to 220 ms (290 ms before the fix); git objects read for the
first 3 functions 565 / 13320 / 859 at e938e2c, 385 / 9262 / 628 now.

## Development iterations of api

Before ae004b6 the api rules went through iterations against the truth of run 49198350673,
not committed as defects because the code was not yet committed: defaulted generic
parameters (minor), `?Sized` as a relaxation, struct-kind changes hiding field findings,
findings under a removed or changed holder, `Copy` added, auto-trait and blanket-trait impls
gone (unknown), modules whose macros declare items (`macro-items`), and the `unread` count.

## Rejected

- Expanding `macro_rules!` bodies to read syn's `ast_struct!` items: the resolver reads
  passthrough templates only; a general expander is a separate piece of work. The items are
  counted as `unread` instead.
- Taking cargo-semver-checks' `Sync`/`Send` bound findings as truth for auto traits: the
  fields may still give the trait, so we say unknown.

## Remaining

- `tests` does not narrow its selection by per-test coverage, so whether that raises its
  precision with 0 missed on `bench/impact/mutate.py` is not measured. Per-test coverage of
  a whole suite (one profile per test) is the cost to weigh; this run did 10 tests.
- syn's macro-declared items (66 breaking changes) need a `macro_rules!` expander.
- `api` reads one crate per library target; proc-macro crates and `#[cfg]`-gated APIs per
  feature set are taken as written, without evaluating `cfg`.
- The first `tests` call on reth is unchanged (2.1 to 2.3 s); the walk work here helped
  `context` only.
- The first `context` on tokio is 5% slower than e938e2c (500 against 477 ms, run
  49207225984), likely the outlines the move and rename checks read (17 to 153 more store
  reads per call on 3 tokio functions, local).
