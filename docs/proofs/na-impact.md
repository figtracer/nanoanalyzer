# Proofs: na-impact

`nanoanalyzer impact` and `tests`: what a change reaches, and which tests can see it. Branch
`swarm/na-impact` on `origin/main` 9293191. Linux proof: workflow `.github/workflows/proof.yml`
on `proof/na-impact-8`, run 49142261343, at 4f91c50 (later commits change docs only).

## Results

RESULTS_TABLE

## Findings

Each was committed test-only first, then fixed. Tests are in `tests/impact.rs`.

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| na-impact-1 | Doc comments were never read: the lexer gives `///` and `//!` kinds of their own, so no documentation test was found | `a_doc_test_of_a_changed_item_is_selected` | 8ec6b90 | f176a18 |
| na-impact-2 | Doc test filters ended in `::`, which no rustdoc name (`src/lib.rs - a (line 2)`) contains | `doc_test_filters_match_the_names_that_rustdoc_gives` | cfd86df | fa64a4b |
| na-impact-3 | Packages outside the root workspace (ripgrep's `fuzz`) were selected; `cargo nextest` at the root rejects `package(=fuzz)` | `packages_outside_the_root_workspace_are_not_selected` | 27c8446 | 72d3ffc |
| na-impact-4 | A name with no exact answer reached units in crates that cannot see them: ripgrep's build script reached the printer through `is_empty`, so every commit selected the whole `ripgrep` package | `a_name_reaches_only_crates_that_can_see_the_item` | a9e4a44 | 9c01d60 |
| na-impact-5 | An empty `[workspace]` table made no entry, so the stateless guest packages counted as members, and nextest failed on `package(=stateless-validator-reth-pico)` (run 49136160218) | `a_package_with_an_empty_workspace_table_is_not_a_member` | 65afeea | 8c02642 |
| na-impact-6 | `#[crate::test]` in axum adds `<name>_with_nest_service` next to `<name>`; the selection named only `<name>` and missed the second (run 49136160218, axum `nest::default_nesting_behavior`) | `a_test_attribute_macro_may_add_tests_to_its_module` | 05eb41c | d93c90c |

na-impact-4 is a precision defect, so its fix is a `feat`; the mutation runs after it check
that it drops no failing test.

Failures at the test-only commits, local, `cargo test --locked --test impact <test> -- --exact`:

```
---- 8ec6b90
thread 'a_doc_test_of_a_changed_item_is_selected' panicked at tests/impact.rs:150:5:
[]
---- cfd86df
thread 'doc_test_filters_match_the_names_that_rustdoc_gives' panicked at tests/impact.rs:269:9:
src/lib.rs - a (line 2): ["a::", "m::S::"]
---- 27c8446
thread 'packages_outside_the_root_workspace_are_not_selected' panicked at tests/impact.rs:336:5:
["cargo test -p fuzz"]
---- a9e4a44
thread 'a_name_reaches_only_crates_that_can_see_the_item' panicked at tests/impact.rs:389:5:
# tests HEAD~1..HEAD: 2 selected (0 certain, 2 possible), 0 whole packages
b  lib
  possible  t  b/src/lib.rs:3
      b::t -> b::go -> a::helper
---- 65afeea
thread 'a_package_with_an_empty_workspace_table_is_not_a_member' panicked at tests/impact.rs:414:5:
["cargo test -p guest"]
---- 05eb41c
thread 'a_test_attribute_macro_may_add_tests_to_its_module' panicked at tests/impact.rs:433:5:
["cargo test -p k --lib -- 'tests::plain' 'tests::uses_a'"]
```

## Rejected

- Confirmed semantic collisions in `swarm` (08522b5, reverted by 5f3c316): a signature-use
  collision kept only when one step of `impact` on the branch head confirms it. On the 928
  reth pairs (run 49134879400) it cut the semantic class from 254 to 244 pairs (99 to 97 with
  a conflict), left the flag at 465 of 755 clean pairs and recall at 172 of 173, and made 40
  branches 15 times slower (0.39 s to 5.86 s warm). The 62% false alarms are the textual
  flag (same item, container or `use` group against `git merge-tree`); a semantic walk does
  not change which pairs git merges cleanly.
- Index copy time (1cf99fd, reverted by 3f1a03c): the theory that a same-size edit in the
  time tick of the index was missed on Linux, for axum's `into_future_outside_tokio` mutant
  `0 -> 1`. Its test (73b9431) passed on Linux without the fix, and the replayed case
  selected the test with and without it (run 49140920675). See the open item below.

## Open

AXUM_OPEN

## Reproduction

```
cargo test --locked --test impact
python3 bench/impact/score.py --stateless <stateless clone> --check
python3 bench/impact/mutate.py --repo <clone> --bin <nanoanalyzer> --store <dir> \
  --rev <rev> --commits N --skip K --out results.jsonl
python3 bench/impact/speed.py --reth <bare reth clone> --heads 10
python3 bench/impact/sem.py --repo <clone> --sem <sem 0.30.1> results.jsonl
```

The `mutate` jobs of the proof workflow run `mutate.py` on ripgrep, axum and stateless; the
`swarm` job runs the swarm score and both speed scripts on reth.
