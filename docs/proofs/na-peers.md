# Proofs for the peer comparison

The tables in `docs/results.md` use the same Rust sources and truth for all three engines.
The branch starts at ab9ac6b. No product code changed. Run 49235329529 at
4679d17 on `proof/na-peers-results` passed all seven jobs, including formatting,
Clippy, the Rust suite and both Python test scripts.

| Repository | Revision | SCIP sites | Missing MCP targets per budget, nanoanalyzer / code-graph-mcp / codebase-memory-mcp | Timed targets | Load before / after |
| --- | --- | ---: | ---: | ---: | ---: |
| tokio | 33148bd | 742 | 0 / 3 / 1 | 27 | 1.55 / 1.82 |
| axum | 7b4c83c | 749 | 0 / 0 / 4 | 26 | 0.91 / 1.90 |
| ripgrep | 3e85c6c | 1,015 | 0 / 1 / 1 | 28 | 1.39 / 2.37 |

Each Linux runner had four CPUs. Load is the one-minute average around the full
comparison. Run 49233359839 had the same site counts, recall and MCP quality.
On axum, codebase-memory-mcp returned 225 callers then and 224 in the final run.
Both runs matched 155. The cause of the one-caller difference is unknown.

## Reproduce

Push the measured commit to a fresh `proof/na-peers-*` branch. Read the three
`Compare on the same runner` steps with `gh run view RUN --log`. The branch runs
`.github/workflows/proof-peers.yml` with read-only access. Each engine builds from
source in its own job. Only the Linux runners transfer and execute the binaries.

| Engine | Source commit | Build |
| --- | --- | --- |
| nanoanalyzer | 4679d17 | `cargo +stable build --release --locked` |
| code-graph-mcp | 531e0e9c955cbcf80bfeddd489b7c2962e1c7e15 | `cargo +1.95.0 build --release --locked`, default features |
| codebase-memory-mcp | 6e4a1b2635c35af2c0cf4ec674bd6ba97d0f46f7 | `scripts/build.sh`, no UI |

Each comparison reads one revision from `bench/compare/repos.tsv`. The workflow
builds one SCIP index with rust-analyzer 1.100.1, all features, build scripts and
procedural macros. It logs the revision and the SHA-256 of the index and binaries.
Each engine gets a separate clone and store. On the runner, the scoring command is
`python3 -u bench/peers/compare.py "$RUNNER_TEMP" NAME`.

## Callers

`edges.Truth` and `callers.samples` draw 100 functions per repository with seed 1.
A target needs one definition and a reference outside a line that starts a use item.
A missing target keeps all its sites in the recall denominator. Only callers in
SCIP files count for precision.

| Engine | How to ask for direct callers |
| --- | --- |
| nanoanalyzer | `callers HEAD` by name, then file and line. Use the existing scorer's certain sites. |
| code-graph-mcp | `get_ast_node` by file and name, check the line and resolve suggestions by node ID. Ask `get_call_graph` for depth 1 with tests and read each caller's span by ID. |
| codebase-memory-mcp | Map name, file and line to one qualified name with `query_graph`. Ask `trace_path` for one inbound hop with tests and map each qualified name back to its span. |

Recall counts distinct truth lines covered. Precision counts returned caller entities
that cover at least one truth line. Both use the existing caller rules. A peer can get
credit for a reference anywhere inside a returned span. nanoanalyzer must report the
line itself. SCIP can omit disabled code and macro expansions, and a reference can
pass a function as a value. These scores describe agreement with that index.

Run 49234411449 stopped at Tokio's `spawn` when the scorer required a complete
traversal. `get_call_graph` has a 200-row limit with no next page. Since 4679d17
the scorer logs that flag and scores the returned callers. All truth sites stay in
the denominator. Only `spawn` in `tokio-test/src/task.rs:42` raised the flag
in the final run. The answer contained 199 callers.

## MCP

`bench/mcp/score.py` draws 30 functions with callers and scores two budgets.
A neighbor matches by file and function name. Each function has the same weight.
Callee recall excludes functions with no truth callees. Missing answers score zero.
A token is four bytes of response text. The adapter converts that byte allowance to
three-byte units for `get_ast_node`.

`context` includes source, test and history entries. `get_ast_node` includes source
and references. `trace_path` in both directions gives the call neighborhood alone.
It identifies functions by qualified name. The adapter looks up file names in that
engine's index, outside the timed request. This score measures which neighbors an
agent can identify. It does not assess source excerpts.

For warm latency, use only common targets at 2,000 tokens. Ask twice in one session
and time the second response over stdio. Rotate engine order across three passes,
starting a session per engine each pass. Pool the second calls for the median.
Exclude startup, indexing and target lookup.

## Mutants

`bench/mcp/mutants.tsv` freezes 27 non-test panic mutants from `bench/impact`.
The commit, path, line, function and failing test names match run 49171461767.
Tokio has no rows. At each original commit, `mutate.mutate` inserts the panic.
The runner commits only that file in a disposable clone so each command sees
the same one-file change.

Use files of reached items from `impact`, all affected files from `affected`
after `reindex`, and impacted symbols from `detect_changes` with `fixpoint`.
Include the changed file for each. Map each failing test to a Rust source file
through its package, target and modules. Check that the file contains the test's
identifier or its macro input. Count a hit per mutant and failure
if that file is in the result. Sum the distinct Rust files per mutant to show how
wide each answer is.

## na-peers-1. Generated axum test names stopped the replay

Run 49233359839 at 740e203 stopped on the first axum mutant. A test ended in
`_with_nest_service`, but only the original name appeared in `matched_path.rs`.

`python3 -B bench/peers/test_compare.py` at a872d48, the test-only commit, gave

```text
ValueError: check_with_nest_service missing in axum/src/lib.rs
Ran 5 tests in 0.002s
FAILED (errors=1)
```

At 6e1fd15 the same command gave

```text
Ran 5 tests in 0.002s
OK
```

The axum test macro emits a second function when it rewrites a call to `nest`.
Only in axum, if the full name is absent, the check accepts the original function
name in the same file.

## na-peers-2. A macro can supply the original identifier

Run 49234411449 at b32daeb passed the first case and stopped at
`nest_1_with_nest_service`. The source supplies `nest_1` to `nested_route_test!`.
The first fix required a literal function declaration.

`python3 -B bench/peers/test_compare.py` at 5a6cac2, the test-only commit, gave

```text
ValueError: nest_1_with_nest_service missing in axum/src/lib.rs
Ran 6 tests in 0.002s
FAILED (errors=1)
```

At 277da9d the same command gave

```text
Ran 5 tests in 0.002s
OK
```

Both forms now share a fixture and the same whole-identifier check. The module
path chooses the file. The identifier check guards against stale fixtures, but
cannot distinguish two uses of the same name within that file. All 870 axum
failure records mapped to source at their five revisions.

## Rejected

File impact cannot establish safe test selection. A reached file may have several
unrelated tests. A test can also run the changed binary without a static call edge.
The separate test-selection proof uses nextest and actual suite runs.
