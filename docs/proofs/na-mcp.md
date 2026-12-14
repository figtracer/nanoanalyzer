# Proofs: na-mcp

`nanoanalyzer mcp`, `context` and `--budget`: the commands as MCP tools for coding agents.
Branch `swarm/na-mcp`, from `origin/main` 0ba427c. Linux proof: workflow
`.github/workflows/proof-mcp.yml` on `proof/na-mcp-2`, run 49181754829, at b1a272b (later
commits change docs only): suite, every scorer's `--check` (compare, itemdiff, queries,
holdout, impact, swarm), edges and callers against SCIP on 5 repositories, and
`bench/mcp/score.py --check` on axum, tokio and ripgrep, with the same numbers as on macOS.

## Results

| Measure | Result |
| --- | --- |
| Conformance, `tests/mcp.rs` over stdio | 13 tests: initialize and versions, tools/list, every tool against its command, errors, malformed input, size limit, budgets, counters, stdout |
| Callers in `context` vs sem 0.30.1, 2000 tokens | axum 0.78 vs 0.68, tokio 0.57 vs 0.29, ripgrep 0.85 vs 0.76 |
| Callees in `context` vs sem 0.30.1, 2000 tokens | axum 0.59 vs 0.80, tokio 0.62 vs 0.33, ripgrep 0.90 vs 0.97 |
| Mutants with a failing test named, 8000 tokens | axum 5 of 6 vs 1, ripgrep 19 of 21 vs 1 |
| Warm `callers` p50 | 0.14 to 0.40 ms vs 6.2 to 9.4 ms |
| Warm context p50 | 27 to 92 ms vs 0.6 to 1.2 ms |
| Warm calls on reth, p50 | `defs` 0.17 ms, `callers` 0.47 ms, `context` 193 ms, `tests` 557 ms; 390 MB |
| Same on Linux (run 49181754829, bf41f744) | `defs` 0.23 ms, `callers` 0.76 ms, `context` 395 ms, `tests` 744 ms; 387 MB |

Tables and method: [results](../results.md#mcp-and-context).

## What was built

- `src/mcp.rs`: the server. A session is `Uninitialized` or `Ready`; `initialize` is the
  transition. One thread, no locks or channels. Each tool builds the `Request` that the
  command line builds and runs it through the same `Session::respond`, so the answers are the
  command's output (`every_tool_answers_as_its_command`).
- `src/context.rs`: `context <rev> <target>`, ranked whole entries packed into a budget.
- `src/budget.rs`: the token estimate (4 bytes) and the cut at whole lines with one marker
  line.
- `src/store.rs`: a record cache of one byte arena and a sorted index, emptied when full;
  `src/cli.rs` `Loads`: the last revisions loaded. `src/impact.rs`: a side keeps the tables
  its walks built.
- `src/source.rs`: revisions resolve through one `git cat-file --batch-check` per session.

## Counters

`warm_calls_reuse_records_and_revisions` (`NANOANALYZER_COUNTERS=1`):

| Call | Store | Revisions loaded, reused | Walks |
| --- | --- | --- | --- |
| `callers` cold | 2 misses, 2 writes | 1, 0 | |
| `callers` again | 0 reads | 1, 1 | |
| `callers` after a commit | 0 reads, 1 miss, 1 write, 1 cache hit | 2, 1 | |
| `callers` on the old revision | 0 reads | 2, 2 | |
| `context`, second time | 0 reads | | no name's uses built again |

On reth a warm `context` reads 0 records from disk (276 cache hits).

## Speed work

| Change | Measure | Before | After |
| --- | --- | --- | --- |
| Walk tables kept in the side (b560e57) | axum context p50 | 69 ms | 38 ms |
| Revisions through one `cat-file` (1e64b7a) | reth warm `defs` p50 | 6.65 ms | 0.17 ms |
| Walk bound to 8 steps (f6298b5, reverted in 0b18ea4) | ripgrep context p50 | 35 ms | 32 ms, and 18 of 21 mutants instead of 19 |

## Findings

No defect in existing code needed a fix in this section. One finding about labels in
`tests` went to the ledger: a possible module pick hides a certain test that it covers, so
the census can say 0 certain (axum 42236ec2c2, `ReadyCheck::new`).

Found in new code while benchmarking, fixed in b560e57 without a test-only commit first:

- the history of a context failed the whole call when a commit's tree was not in the clone
  (a blobless clone): it is now one `history` entry, `unavailable: <error>`;
- functions named as values (`map(f)`) were possible callers; they are callers now
  (`context_lists_functions_named_as_values`).

## Rejected

- Possible callees by name for method calls with no exact answer (at most 3 candidates): no
  gain in callee recall on axum, and wrong entries such as `Handle::take` for `mem::take`.
- A step limit on the context's walk: see Speed work.
