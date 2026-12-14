# Proofs: na-covsel

`tests --coverage <rev>` narrows the selection by the per-test coverage of the whole suite,
imported with `coverage import <rev> --suite`. Branch `swarm/na-covsel`, from `origin/main`
7b7b1f1. Linux proof: workflow `.github/workflows/proof-na-covsel.yml` on
`proof/na-covsel-3`, run 49219512586 at 84ad82d, all 22 jobs green: suite, every scorer's
`--check`, SCIP scores on 5 repositories, `api`, `bench/coverage/check.py` with the suite
import, and 13 `bench/impact/mutate.py --coverage` shards. Later commits change docs only.

## Results

`bench/impact/mutate.py --coverage` (`bench/impact/summary.py` over the artifacts of run
49219512586). For each commit the suite's per-test coverage is collected at its parent
(`bench/coverage/suite.py`); each history check and mutant is ruled with that coverage, and
each history check also with the coverage 1, 2, 4 and 8 commits older. A failing test is
missed when the narrowed `nextest` filter does not list it (as in na-select: fails twice on
one side, passes twice on the other, and alone).

### Safety

| repo | checks | failing | missed (no coverage / coverage / older coverage) |
| --- | --- | --- | --- |
| axum | 89 (24 commits, 65 mutants, 51 older) | 2125 | 0 / 0 / 0 |
| ripgrep | 101 (40 commits, 61 mutants, 100 older) | 5201 | 0 / 0 / 0 |
| serde | 14 (14 commits, 0 mutants, 28 older) | 0 | 0 / 0 / 0 |
| stateless | 50 (16 commits, 34 mutants, 20 older) | 52 | 0 / 0 / 0 |

0 missed of 7378 failing tests, with the parent's coverage and with older coverage (199
older rulings). serde's 14 commits change attributes and manifests only, so there is no
function body to rule; at 2 of its revisions a dependency (trybuild) does not build
against the revision's serde, so no coverage was taken there.

### Precision

| repo | selected over history: without / with coverage | on mutants | time saved over history: without / with |
| --- | --- | --- | --- |
| axum | 95.9% / 90.0% | 54.5% / 44.4% | 48.7% / 49.1% |
| ripgrep | 74.5% / 64.8% | 59.0% / 26.6% | 44.2% / 48.9% |
| serde | 92.6% / 92.6% | - / - | 72.1% / 72.4% |
| stateless | 43.1% / 42.5% | 14.4% / 13.2% | 16.1% / 16.5% |

Tests selected over the commits (history) and the mutants, without and with the parent's
coverage. 36 of 101 ripgrep checks, 11 of 89 axum checks and 4 of 50 stateless checks drop
tests; 30437, 3746 and 16 tests in all. Time saved is suite time minus the selection's
measured run time, so it moves less than the count: ripgrep's dropped tests are its fast
integration tests (each runs `rg` once), stateless's slow fixture tests run what most
commits change. `tests --coverage` takes 0.18 s (ripgrep), 0.36 s (axum) and 0.88 s
(stateless) per check at the median, against 0.16, 0.21 and 0.035 s without.

### Staleness

| repo | coverage | commits since it (median) | selected over history |
| --- | --- | --- | --- |
| axum | none | | 95.9% |
| axum | parent | 0 | 90.0% |
| axum | 1 older (n=21) | 1 | 95.3% (same commits: 95.3% without, 88.6% with the parent's) |
| axum | 2 older (n=18) | 2 | 94.5% (same commits: 94.5% without, 92.1% with the parent's) |
| axum | 4 older (n=12) | 5 | 91.8% (same commits: 91.8% without, 88.1% with the parent's) |
| ripgrep | none | | 74.5% |
| ripgrep | parent | 0 | 64.8% |
| ripgrep | 1 older (n=36) | 1 | 74.5% (same commits: 76.4% without, 65.6% with the parent's) |
| ripgrep | 2 older (n=32) | 2 | 80.2% (same commits: 80.2% without, 68.1% with the parent's) |
| ripgrep | 4 older (n=24) | 5 | 79.8% (same commits: 79.8% without, 67.8% with the parent's) |
| ripgrep | 8 older (n=8) | 12 | 91.0% (same commits: 91.0% without, 75.8% with the parent's) |
| serde | none | | 92.6% |
| serde | parent | 0 | 92.6% |
| serde | 1 older (n=12) | 1.5 | 91.4% (same commits: 91.4% without, 91.4% with the parent's) |
| serde | 2 older (n=10) | 5.5 | 89.8% (same commits: 89.8% without, 89.8% with the parent's) |
| serde | 4 older (n=6) | 11 | 83.1% (same commits: 83.1% without, 83.1% with the parent's) |
| stateless | none | | 43.1% |
| stateless | parent | 0 | 42.5% |
| stateless | 1 older (n=12) | 1 | 44.0% (same commits: 44.0% without, 43.2% with the parent's) |
| stateless | 2 older (n=8) | 2.5 | 38.3% (same commits: 38.3% without, 37.2% with the parent's) |

Coverage older than the parent gains almost nothing: of 199 older rulings, 1 drops a test.
The commits in between add or change signatures, manifests or tests that reach the `rg`
binary or the package, and every test such a change reaches stays (rule 5 of `tests
--coverage` in [cli.md](../cli.md)). Where the commits in between are all body changes of
other files, older coverage still narrows (`changes_since_the_coverage_revision_keep_the_tests_they_reach`).
Coverage pays off when it is taken at the base of each change, as a CI job on the main
branch does.

### Cost

| repo | revisions | tests (left out) | seconds: build and list / run / export / import (median) | profiles | reports | stored (bytes per test) |
| --- | --- | --- | --- | --- | --- | --- |
| axum | 24 | 463.5 (0 over all) | 14.4 / 10.95 / 78.9 / 1.1 | 1987 MB | 2512 MB | 72 KB (154) |
| ripgrep | 40 | 1267 (65 over all) | 3.95 / 28.3 / 39.4 / 0.8 | 908 MB | 696 MB | 262 KB (207) |
| serde | 14 | 410 (0 over all) | 8.9 / 6.7 / 7 / 0.4 | 153 MB | 887 MB | 55 KB (135) |
| stateless | 16 | 32 (18 over all) | 8.9 / 61.2 / 1.75 / 0 | 15 MB | 2 MB | 3 KB (90) |

Per revision, on a 4-CPU Linux runner: an instrumented build and `nextest list`, the suite
run with one profile directory per test, `llvm-profdata merge` and `llvm-cov export` per
test, and one `coverage import --suite`. Medians of the whole collection: ripgrep 76 s,
axum 104 s, stateless 73 s (528 s at most: its fixture suite), serde 24 s. Export
dominates where tests are many (one `llvm-cov export` per test). The store keeps one record
per blob that a test ran: ripgrep 1267 tests in 262 KB, 207 bytes per test, from 696 MB of
lcov reports. Tests left out (kept by the rule): those whose binary wrote no profile of its
own (ripgrep 65 over 40 revisions, stateless 18 over 16). 0 report lines past a blob's end.

sem 0.30.1 has no coverage input to `impact --tests` (`sem impact --help`), so there is no
comparison.

## The rule

A selected test is dropped only if the suite has it, every pick that selects it is
possible and not of a whole package, every change that reaches it is a soft change of a
function body that coverage checks (the blob at `from` is the one the suite has; the items
match; the function has an instrumented line), and it ran none of those functions; with
coverage older than `from`, the same holds for `<rev>..<from>`. A soft change: a body-only
change of a non-`const`, non-generated function in a crate's code, without attribute
macros, startup or `no_mangle` attributes on it or around it, holding only functions, and
calling no macro that may implement a trait. Everything else is walked as before and keeps
what it reaches. Details: [cli.md](../cli.md), [design.md](../design.md).

## Findings

Each was committed test-only first, then fixed.

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| na-covsel-1 | `--stats` counted only tests that a whole package, `under` or doc-test pick selects; a test selected by its exact name counted 0 (`tests_selected` 0 of 2) | `the_census_counts_the_tests_selected_by_name` (`tests/impact.rs`) | 0f42b90 | 4cf1aca |
| na-covsel-2 | A soft change whose body calls a macro that may implement a trait (another crate's macro, or a local `macro_rules!` with `impl` in its tokens) was ruled by coverage, so a test that uses the trait impl and never ran the function was dropped | `a_body_that_calls_a_macro_that_may_implement_a_trait_is_not_ruled_out` (`tests/coverage.rs`) | b774099 | db48252 |
| na-covsel-3 | `coverage import --suite` mapped a report file outside the repository to a tree path it ends with (a dependency's `src/t.rs`), storing another crate's lines as the repository's | `a_suite_maps_only_the_files_of_the_repository` (`tests/coverage.rs`) | 26a7c71 | 04f3856 |
| na-covsel-4 | A function changed in its body and also seeded by a changed import (`SeedWhy::Import`) kept only the import's possible level, so its tests lost `certain` (stateless `bench/impact/score.py --check` failed on 8 commits, run 49211547510) | `a_changed_function_that_an_import_also_seeds_stays_certain` (`tests/impact.rs`) | a95bef2 | 8d1a68e |
| na-covsel-5 | The narrowed nextest filter added `& !(test(=n))` to every pick, so a pick of one dropped test grew instead of going; on ripgrep (1274 picks by name) the `-E` argument passed Linux's 128 KiB limit and could not run (`Argument list too long`, `mutate (ripgrep, 0)`, run 49211547510) | `a_test_that_ran_none_of_the_changed_functions_is_dropped` (`tests/coverage.rs`) | fbfdce7 | 60577b0 |

### na-covsel-1

```text
cargo test --locked --test impact the_census_counts_the_tests_selected_by_name
panicked at tests/impact.rs:761:5:
... "tests_known":2,"tests_selected":0, ...
```

`covers` matched a `Test(m)` pick against a test only as a module prefix; it now also
matches the same name and names under it (`under`). Existing defect, from before this
branch.

### na-covsel-2

```text
cargo test --locked --test coverage a_body_that_calls_a_macro_that_may_implement_a_trait_is_not_ruled_out
panicked at tests/coverage.rs:544:9:
coverage at HEAD~1: 1 of 2 tests that picks select dropped; the suite has 2
  dropped  k$tests::calls_t: ran none of the changed functions
```

A change is soft only if no token of the function is a macro call that may implement a trait
(`MacroTraits::impls` of the macro by name, which is true for any macro the repository does
not define) or a known registering macro. The walk already selects through such calls; the
fix keeps coverage from overruling it. Both the foreign and the local macro case are in the
test.

### na-covsel-3

```text
cargo test --locked --test coverage a_suite_maps_only_the_files_of_the_repository
panicked at tests/coverage.rs:564:5:
imported 1 tests at HEAD: 1 blobs, 0 test rows, 39 bytes stored from 55 bytes of reports
```

The suite import took the one-file import's suffix match. A per-test report lists every
instrumented file the test ran, dependencies included, so a suffix match can store lines of
another crate as the repository's, and the fingerprint does not catch it when the line
numbers fall inside the blob. The suite import now takes a path under the repository root or
a path of the tree, exactly.

### na-covsel-4

```text
cargo test --locked --test impact a_changed_function_that_an_import_also_seeds_stays_certain
panicked at tests/impact.rs:790:5:
# tests HEAD~1..HEAD: 1 selected (0 certain, 1 possible), 0 whole packages
  possible  tests::uses_f  src/lib.rs:10
```

The new soft seeds were merged after the other seeds and dropped when another cause seeded
the unit, so the unit kept the weaker reason. Every soft seed is now a seed, and the dedup
keeps the strongest reason by `SeedWhy` order, as before this branch. Found by
`bench/impact/score.py --check` on stateless in run 49211547510; it now matches its
baseline.

### na-covsel-5

```text
cargo test --locked --test coverage a_test_that_ran_none
panicked at tests/coverage.rs:336:5:
# tests HEAD~1..HEAD: 2 selected (0 certain, 2 possible), 0 whole packages
k  lib
```

A pick of test `n` whose `n` is dropped now keeps only `test(/^n::/)` (tests that a macro
may generate under the name, which the suite may not have), with no exclusion term, so the
filter shrinks with each dropped test. A pick of a module still names each dropped test
under it once.

## Rejected

- Trusting coverage of another blob of a changed file by matching items by name: a moved
  line range is not the code that ran. A changed file needs coverage of its blob at `from`.
- Ruling tests by line instead of by item: the rule needs only "ran the function", and items
  keep the record at 1 bit per item per test.
- Expressing the narrowed filter as the kept tests: a test that the suite does not have
  (new at `to`) would not run.

## Remaining

- Older coverage gains almost nothing on these repositories; collecting at each base is the
  way to use it.
- A test that runs other code from run to run, or a child process that clears its
  environment, can defeat the record; the suite run is trusted (design.md, Limits).
- A pick of a module names each dropped test under it, so a filter over a very large module
  can still pass 128 KiB.
- `cargo test` commands drop only picks of one dropped test.
