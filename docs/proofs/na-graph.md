# Proofs: na-graph

Faster `context` and `tests` in one MCP session, more callees in `context`, and the open
ledger finding on `tests`. Branch `swarm/na-graph`, from `origin/main` eb794b5. Linux proof:
workflow `.github/workflows/proof-na-graph.yml` on `proof/na-graph-2`, run 49196262068, at ad0c539 (later commits change docs only): suite, every
scorer's `--check` (compare, itemdiff, queries, holdout, impact, swarm), edges and callers
against SCIP on 5 repositories, `bench/mcp/score.py --check` and `bench/mcp/latency.py
--check` on axum, tokio and ripgrep, and the latency of eb794b5 beside.

## Results

macOS, Apple M5 Pro, warm store, `bench/mcp/latency.py` (a repeated call, p50) and
`bench/mcp/score.py`. Before is eb794b5.

| Measure | Before | After | sem 0.30.1 |
| --- | --- | --- | --- |
| Warm `context`, axum / tokio / ripgrep | 25 / 16 / 31 ms | 3.3 / 1.2 / 2.1 ms | 0.6 / 1.2 / 1.2 ms |
| Warm `context`, reth (local, 76bed73) | 195 ms | 12.7 ms | |
| Warm `tests`, axum / tokio / ripgrep / reth | 28 / 139 / 47 / 557 ms | 5.8 / 11 / 2.8 / 142 ms | |
| First `context` of a session, axum / tokio / ripgrep / reth | 68 to 90 / 278 / 18 / 978 ms | 112 / 205 / 85 / 869 ms | |
| First `tests`, axum / tokio / ripgrep / reth | 72 to 87 / 328 / 83 to 109 / 1141 ms | 51 / 198 / 44 / 833 ms | |
| Peak RSS, axum / tokio / ripgrep / reth | 43 / 117 / 44 to 45 / 391 MB | 48 / 134 / 50 / 405 MB | |
| Callees in `context`, 2000 tokens, axum / tokio / ripgrep | 0.59 / 0.62 / 0.90 | 0.72 / 0.68 / 1.00 | 0.80 / 0.33 / 0.97 |
| Callers, 2000 tokens | 0.78 / 0.57 / 0.85 | 0.78 / 0.57 / 0.85 | 0.68 / 0.29 / 0.76 |
| Mutants with a failing test named, 2000 tokens, axum / ripgrep | 5 of 6 / 17 of 21 | 6 of 6 / 17 of 21 | 2 of 6 / 1 of 21 |
| Failing tests named, 2000 / 8000 tokens, ripgrep | 38% / 52% | 42% / 56% | 0.04% |
| Edges precision vs SCIP, 5 repositories | `--check` passes | `--check` passes | |

Linux, run 49196262068 (`ubuntu-latest`, warm store, eb794b5 measured in the same job):

| Repository | Warm `context` | Warm `tests` | First `context` | First `tests` | Peak RSS |
| --- | --- | --- | --- | --- | --- |
| axum | 36 -> 5.1 ms | 48 -> 8.8 ms | 106 -> 203 ms | 129 -> 89 ms | 39 -> 42 MB |
| tokio | 58 -> 3.6 ms | 307 -> 26 ms | 543 -> 467 ms | 703 -> 490 ms | 110 -> 118 MB |
| ripgrep | 42 -> 3.2 ms | 75 -> 5.1 ms | 28 -> 112 ms | 130 -> 74 ms | 40 -> 43 MB |
| reth (bf41f74) | 515 -> 44 ms | 989 -> 77 ms | 826 -> 1773 ms | 3162 -> 2312 ms | 387 -> 404 MB |

The answers are the same as before for every query of the speed work: 40 `context` answers
on each of axum, tokio and ripgrep and 20 on reth compare equal byte for byte after each
step, and the history equals `git log` on stateless (21 paths), this repository (19), reth
(25) and tokio (15).

Targets not met: warm `context` is still above sem 0.30.1 on axum and ripgrep, and 12.7 ms
on reth against 10. The first `context` of a session is slower on axum and ripgrep, and the
peak RSS is 11 to 15% higher on the small repositories (see Remaining).

## Findings

Each was committed test-only first, then fixed.

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| na-graph-1 | Ledger: a possible module pick (`tests::*`) hid a certain test that it covers, so `tests` said 0 certain (axum 42236ec2c2, a body edit of `ReadyCheck::new`: 197 selected, 0 certain) | `a_possible_module_pick_keeps_the_certain_test_it_covers` (`tests/impact.rs`) | d5f1425 | 50fa7c1 |
| na-graph-2 | After a failed fetch `git cat-file` exited, and every later call of the MCP session failed with it | `a_failed_fetch_in_a_context_does_not_end_the_mcp_session` (`tests/source.rs`; driven through an old manifest since f78429e) | 31c4620 | 5ab0dc8 |
| na-graph-3 | The history of a `context` fetched old blobs one by one in a blobless clone | `context_history_does_not_fetch_in_a_partial_clone` (`tests/source.rs`) | 895fa3f | 3a45b97 |
| na-graph-4 | `self.find_at()` in a trait's default method was `unknown` when an impl of the same trait for `&M` also has `find_at` (ripgrep `Matcher::try_find_iter_at`) | `a_self_call_in_a_trait_with_an_impl_for_references_is_the_trait_method` (`tests/edges.rs`) | 68e7c01 | f50a2e4 |
| na-graph-5 | `context` left out the calls of a function declared in the target's body | `context_lists_the_calls_of_the_functions_declared_in_the_item` (`tests/mcp.rs`) | 0c9a5c0 | 5c9f0a0 |
| na-graph-6 | `context` gave nothing for a call with no exact answer, even with one function of that name in the repository | `context_lists_what_a_call_with_no_exact_answer_may_call` | 0c9a5c0 | 5c9f0a0 |
| na-graph-7 | A possible group of tests that holds a certain test ranked after every certain entry, so the budget cut it and the certain test's group with it | `context_ranks_a_possible_group_of_tests_with_the_certain_test_it_holds` | 0c9a5c0 | 5c9f0a0 |

Why each fix is complete:

- na-graph-1: a pick hides another only if it covers it and is at least as certain; the
  census takes the certain pick of two equal ones. The stateless impact baseline shows the
  one change this makes there: at 7be49263a5 the two certain `host_execution` tests are
  listed (new `bench/impact` baseline, 5d8acce).
- na-graph-2: every object read goes through one `Batch` that starts `git cat-file` again
  when it has exited, so no path reads through a dead process.
- na-graph-3: the history asks `present()` before it reads a blob and reads outlines of
  present blobs only, so no read in the history can fetch.
- na-graph-4: a loose impl now blocks the trait's method only if it is of another trait;
  edges precision stays at the baseline on 5 repositories (ripgrep 20155 of 20155 resolved
  right, 33 more than before; tokio 7 more, axum 2 more).
- na-graph-5 to 7: the callees of `context` are those of every function whose range lies in
  the target's, and the rank of a possible test group is the rank of the certain tests it
  covers.

Failures at the test-only commits, local, `cargo test --locked --test <suite> <test>`:

```
---- d5f1425
thread 'a_possible_module_pick_keeps_the_certain_test_it_covers' panicked at tests/impact.rs:132:5:
# tests HEAD~1..HEAD: 1 selected (0 certain, 1 possible), 0 whole packages
k  lib
  possible  tests::*  src/lib.rs:9
---- 31c4620
thread 'a_failed_fetch_in_a_context_does_not_end_the_mcp_session' panicked at tests/source.rs:1108:5:
{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"nanoanalyzer: git cat-file exited while reading object 95e68a01..."}],"isError":true}}
---- 895fa3f
thread 'context_history_does_not_fetch_in_a_partial_clone' panicked at tests/source.rs:1127:5:
## history
  93d129aa05 2026-12-14 [added] c4
---- 68e7c01
thread 'a_self_call_in_a_trait_with_an_impl_for_references_is_the_trait_method' panicked at tests/edges.rs:1570:5:
  left: ["unknown: method call"]
 right: ["k::Tr::find_at"]
---- 0c9a5c0
thread 'context_lists_the_calls_of_the_functions_declared_in_the_item' panicked at tests/mcp.rs:596:9:
## callees
  k::inner  (fn, src/lib.rs:30)
thread 'context_lists_what_a_call_with_no_exact_answer_may_call' panicked at tests/mcp.rs:611:5:
## types
  k::P  (struct, src/lib.rs:26)  `pub struct P`
thread 'context_ranks_a_possible_group_of_tests_with_the_certain_test_it_holds' panicked at tests/mcp.rs:625:5:
# left out: 1 possible callers, 1 possible tests; raise the budget for them
```

Repro of na-graph-1 on axum: `nanoanalyzer -C axum tests 42236ec2c2^..42236ec2c2` with a body
edit of `ReadyCheck::new`: before, 197 selected (0 certain, 197 possible); after, 198 (1
certain, 197 possible).

## Speed work

| Change | Measure | Before | After |
| --- | --- | --- | --- |
| History walked in the process as `git log` simplifies it (3cc1ce5); per-file reach rows and per-side memos (45ad41b, 3b940b4); walk over arenas of uses with per-unit plans (b0b3a5b to d17dcc5); picks told only when kept (b13cfd1); history compared from the root with its answers kept (01e7f73, 035f534) | warm `context` p50, axum / tokio / ripgrep / reth | 25.3 / 16.3 / 23.6 / 192 ms | 4.0 / 0.91 / 2.4 / 13.8 ms |
| Same | uses looked at per warm reth call | 635000 (before d17dcc5) | 293000 |
| Definitions by name from a sorted index (182ece3) | reth warm `context` | 13.8 ms | 13.3 ms |
| Kept picks checked per package and binary (5ad8ebb) | reth warm `context` | 13.3 ms | 13.1 ms |
| Uses in shared arenas, tokens by index (72fe27d); at most 1 MiB of raw trees (f4876c5) | tokio peak RSS | 149 MB | 132 to 134 MB |

The sorted list of pending uses that 8b3a4aa replaced by an arena cost reth 4241 profile
samples in `memmove`; the parsed-tree cache that 035f534 replaced held reth at 444 MB.

Counters (`NANOANALYZER_COUNTERS=1`), 40 warm `context` calls on reth: 0 store reads, 3 git
objects read, the uses of 19072 names built once, 866724 units expanded and 11738465 uses
looked at (about 21700 and 293000 per call). Profile of a warm reth call: walk 46%, test
selection 24%, definitions by name 14% before 182ece3.

## Rejected

- A full graph of predecessors built per revision: 4.3 million edges on axum and 5.4 million
  on tokio, more memory than the tables it would replace.
- A memo of whole answers: `score.py` asks each function once per session, so it would not
  count; the per-revision tables serve both.
- A cache of parsed trees in the history: reth RSS 444 MB (+11.8%); raw trees instead, now
  at most 1 MiB.
- Possible callees ranked right after the callees: axum callees 0.86 to 0.92, but failing
  tests named at 2000 tokens fell from 0.25 to 0.05. At 2 or 3 steps: no callee gain, 0.14.
  As 3 short lines after the callees: 0.86 and 0.17. As short lines in the possible group:
  callees at 8000 tokens 0.79, failing tests at 2000 tokens 0.22. They rank last.

## Remaining

- Warm `context`: 3.3 and 2.1 ms on axum and ripgrep against sem's 0.6 and 1.2, and 12.7 ms
  on reth against the 10 ms target. The walk still expands about 21700 units per reth call;
  a per-revision reach summary of the units most calls reach is the next step.
- First `context` of a session on axum and ripgrep: 112 and 85 ms against 68 to 90 and 18.
  The history reads every commit once without the commit-graph; reading the commit-graph
  and its changed-path filters would remove most of it.
- Peak RSS on macOS: +11% on axum and ripgrep, +15% on tokio (the walk tables of the
  revision, about 12 MB on tokio), +4% on reth. On Linux +7 to 8%, and +4% on reth.
- First `context` on Linux reth: 1.77 s against 0.83 s, the same cold history walk over
  reth's long history.
- Callees on axum 0.72 against sem's 0.80: `.route` in macro arguments, `.layer` crowded out
  by 153 callers at 8000 tokens, `into_response` with 71 candidates. ripgrep's one miss is
  `stderr_error` in the arguments of `ignore_message!`.
