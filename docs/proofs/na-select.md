# Proofs: na-select

`tests` selects fewer tests and runs faster, with no failing test missed. Branch
`swarm/na-select`, rebased on `origin/main` b60e4c6. Linux proof: workflow
`.github/workflows/proof-impact.yml` on `proof/na-select-5`, run 49171461767, at d4008a6
(later commits change docs only). Each check also records what main's binary (b60e4c6)
selects on the same change.

## Results

| Measure | main b60e4c6 | this branch |
| --- | --- | --- |
| Failing tests missed, run 49171461767 | 0 of 3442 | 0 of 3442 (ripgrep 2519, axum 884, stateless 39), 72 commits, 84 mutants |
| Tests selected over history: ripgrep, 30 commits | 88.7% | 74.2% |
| axum, 16 commits | 100% | 93.8% |
| stateless, 12 commits | 73.1% | 49.3% |
| serde, 14 commits (new) | 92.6% | 92.6% |
| Tests selected on mutants: ripgrep / axum / stateless | 63.2% / 49.1% / 28.6% | 61.3% / 49.1% / 15.4% |
| Time saved over history: ripgrep / axum / stateless / serde | 37% / 39% / 11% / 74% | 45% / 48% / 15% / 73% |
| Commits that select every package: axum / stateless (main: run 49162595811) | 3 / 5 | 1 / 3 |
| stateless, 30 commits (`bench/impact/score.py`): every package | 12 | 4 |
| `tests` on reth, 10 PRs, warm / cold (median, Linux) | 4.78 s / 6.45 s | 3.26 s / 4.95 s |
| sem 0.30.1 on the same failing tests (run 49167104980 checks) | | listed 131 of 3447 |

Times are the shorter of two runs of each selection, in turns, on one runner. The main column
for time and speed comes from run 49143555925 (speed) and the `base_selected` fields of run
49171461767. serde's mutants found no function to mutate that builds, and its history had
no failing test, so serde shows precision only. Details: [results](../results.md#impact-and-tests).

Where precision stays low:

- ripgrep's integration tests run the `rg` binary, so a change the binary reaches selects
  all of them (about 1000 of 1270).
- axum: a lockfile change of a member reaches every member that depends on it; most
  commits reach `axum` through common names in macro arguments.
- serde: crate-level attributes (`#![cfg_attr(..)]`) and version bumps in manifests select
  the package and its dependents.

## Speed

On reth 76bed73b88 (`tests 76bed73b88~1..76bed73b88`, warm, local, load 1.4), 3.35 s to
2.04 s. The walk hashed each name of a file with blake3 until it found the one looked up:
30.6 million hashes for this range (counted with a temporary counter), 37% of the samples.
The index now keeps `(hash, file, symbol)`, so the walk hashes none. Expansion sites already
reached are skipped: 607 thousand edges to 486 thousand.

## Findings

Each was committed test-only first, then fixed. Tests are in `tests/impact.rs`.

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| na-select-1 | A doc test from `#[doc = include_str!("x.md")]` was never selected when its item changed: the documentation was a file the marks did not read | `a_doc_test_from_an_included_file_is_selected_with_its_item` | 25e8fb2 | a212628 |
| na-select-2 | A `trybuild` case (a `.rs` file in no crate) that uses a changed item selected nothing: no edge led from the case to the test that compiles it | `a_file_in_no_crate_selects_the_tests_that_name_it` | 5b396ea | a212628 |
| na-select-3 | A data file selected its whole package, though one unit names it (precision) | `a_changed_file_selects_the_units_whose_strings_name_it`, `files_that_no_code_names_select_nothing` | 5b396ea | a212628 |

Failures at the test-only commits, local, `cargo test --locked --test impact`:

```
---- 25e8fb2
thread 'a_doc_test_from_an_included_file_is_selected_with_its_item' panicked at tests/impact.rs:467:5:
assertion `left == right` failed
  left: []
 right: ["cargo test -p k --doc -- 'a'"]
---- 5b396ea
thread 'a_changed_file_selects_the_units_whose_strings_name_it' panicked at tests/impact.rs:496:9:
assertion `left == right` failed: k/data/x.txt
  left: ["cargo test -p k"]
 right: ["cargo test -p k --lib -- 'tests::reads'"]
thread 'a_file_in_no_crate_selects_the_tests_that_name_it' panicked at tests/impact.rs:514:5:
assertion `left == right` failed
  left: []
 right: ["cargo test -p k --test ui -- 'ui'"]
thread 'files_that_no_code_names_select_nothing' panicked at tests/impact.rs:357:9:
assertion `left == right` failed: data/used.txt
  left: ["cargo test -p k"]
 right: ["cargo test -p k --lib -- 'tests::t'"]
```

Why complete: na-select-1 resolves `include_str!` paths relative to the file and to
`CARGO_MANIFEST_DIR`, and an include it cannot resolve keeps the old rule (the doc test may
name anything). na-select-2 reaches a no-crate `.rs` file's tests through every unit whose
strings name the file or, for tests and build scripts, a directory of it; a no-crate file no
string names still selects its package.

Precision changes, each with tests in `tests/impact.rs` (feature commits ee585c7, 28a715f,
0f484a1): lockfile diff per package; `[workspace.dependencies]` and descriptive manifest
keys; procedural macro crates (own items, expansion sites, tests that do not widen); macro
calls through `use .. as`, in impls; non-exported `macro_rules!`; inner doc comments.

### Harness

| Change | Evidence |
| --- | --- |
| nextest stops a test after 60 s (8476194). axum's longest job took about 2.5 h in run 49143555925; 39 minutes now | run 49171461767 |
| A missed test must repeat its result when run alone, on both sides (8b617ec, d4008a6). ripgrep's `ignore` walk tests fail in 23 of 30 module runs without any change (run 49161904725) and `symlink_loop_above_root_no_ignores` in 0 of 30 runs alone, with or without the mutant (run 49162182271); runs 49160282278 and 49167104980 had counted such tests as missed on 138deed, whose change no path from them reaches | runs 49161904725, 49162182271 |
| main's binary is built in its own target directory (e93316a). With one shared directory cargo kept the first build's library, so run 49162595811 measured main twice; the job now fails if both binaries are equal | run 49162595811 |

Run 49162595811 is still a safety run of main on the larger matrix: 0 missed of 3443.

## Rejected

- Trait items by receiver type: a `Type::name` with no inherent `name` reaching only traits
  that `Type` implements. Rejecting every trait item for such paths (an upper bound) changed
  no selection on ripgrep, axum or stateless; other chains reach the same tests.
- Mapping a dependency added to a member manifest to its feature-unified users: a new
  dependency can change the features of a crate other members use, so a member manifest
  change still selects the package and its dependents.

## Reproduction

```
cargo test --locked --test impact
python3 bench/impact/score.py --stateless <stateless clone> --check
python3 bench/impact/census.py --repo <clone> --rev <rev> --commits N --bin <nanoanalyzer>
python3 bench/impact/mutate.py --repo <clone> --bin <nanoanalyzer> --base-bin <main's> \
  --store <dir> --rev <rev> --commits N --skip K --out results.jsonl
python3 bench/impact/sem.py --repo <clone> --sem <sem 0.30.1> results.jsonl
```
