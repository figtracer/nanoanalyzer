# Proofs: na-reuse

The study of reusing nanorust is in [reuse.md](../reuse.md). The reuse was dropped and the
study stays as a record. One fix on nanoanalyzer's side came out of it. Branch
`swarm/na-reuse`, rebased on `origin/main` 3cd5545. Linux proof: workflow
`.github/workflows/proof-na-reuse.yml` on `proof/na-reuse-2`, run 49241172535, all 21 jobs
green: the suite, every scorer's `--check` (edges, callers and api also with `--macros`), SCIP
scores on 5 repositories, `api`, the coverage check, 10 `bench/impact/mutate.py` shards, and
cold `index HEAD` before and after.

## na-reuse-1: a cold outline lexed each file twice

The nesting bound (`nesting::nesting`) lexed the file, and then `SourceFile::parse` lexed it
again. Now `outline::parse_text` lexes the file once, reads the nesting bound from those
tokens, and parses the same tokens. The tree is built as `SourceFile::parse` builds it. For
the CLI, the parse process makes the nesting check, and a refused file comes back as status
2 of the worker protocol, so the error and its path stay the same.

- Reproduce: `cargo test --locked --test lex_once`.
- Test-only commit 2c8cdb6:
  ```text
  assertion `left == right` failed: pub fn a() {}
    left: 2
   right: 1
  test result: FAILED. 0 passed; 1 failed
  ```
- Fix commit 329760c. The same command passes, and so does the whole suite (329 tests).
- Counters (`bench/reuse`, `LEXES=1`, every file of the 8 repositories of the study): from
  10460 lexes to 5230, which is one per file plus one per local macro expansion. For reth:
  3168 to 1584 for 1440 files.
- The outlines did not change: root digests of `index HEAD` are equal before and after on
  all 6 repositories, and `bench/compare/score.py --check` passes.

Cold `index HEAD`, run 49241172535 (`bench/reuse/cold.py`, 7 runs in turns, medians, load
under 2.7). Before is main 3cd5545:

| Repository | Wall s, before / after | CPU s, before / after | Peak RSS MB | Store MB |
| --- | --- | --- | --- | --- |
| reth | 1.01 / 0.94 (-6.2%) | 2.85 / 2.68 (-6.1%) | 28 / 27 | 19.6 / 19.6 |
| axum | 0.16 / 0.15 (-1.2%) | 0.34 / 0.33 (-4.2%) | 8 / 8 | 1.7 / 1.7 |
| ripgrep | 0.11 / 0.10 (-5.1%) | 0.25 / 0.24 (-5.1%) | 8 / 8 | 1.1 / 1.1 |
| serde | 0.12 / 0.12 (-2.4%) | 0.25 / 0.23 (-5.4%) | 9 / 9 | 1.1 / 1.1 |
| syn | 0.15 / 0.15 (-3.8%) | 0.36 / 0.35 (-4.1%) | 10 / 10 | 1.6 / 1.6 |
| tokio | 0.36 / 0.35 (-2.9%) | 0.88 / 0.83 (-5.4%) | 11 / 11 | 4.0 / 4.0 |

Mutants (10 shards): 74 history checks and 84 mutants, 3444 failing tests, 0 missed, and
237 flaky tests left out.

Limit: facts, marks, api and `--macros` expansion still lex twice: once for the check, and
once in their own parse. Those files were not part of this change.
