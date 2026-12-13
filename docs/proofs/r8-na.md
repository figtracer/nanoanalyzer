# Proofs: r8-na

Round-8 verification of nanoanalyzer: make a stack overflow impossible to turn into an abort
of a command, by construction. Branch `swarm/r8-na`, from `origin/main` 78b6e6f. All local
runs use the target directory and stores of this round only.

Local runs: macOS 26.5.1 (arm64), rustc 1.98.0. Linux runs: GitHub Actions `ubuntu-latest`
(rustc 1.100.1, git 2.56.1, 4 CPUs), workflow `.github/workflows/proof.yml` with
`proof/oom.sh`, `proof/cost.sh` and `examples/r8_same.rs`, on two branches:

- `proof/r8-na-linux` (cee35f3 plus the workflow), run
  [49052918309](https://github.com/figtracer/nanoanalyzer/actions/runs/49052918309);
- `proof/r8-na-final` (b952b3b plus the workflow), run
  [49053432584](https://github.com/figtracer/nanoanalyzer/actions/runs/49053432584).

Both runs give the same results. The figures below are from the second unless said.

Words used below: *base* is 78b6e6f, *new* is the tip of this branch.

## Design

### Why not a threshold

The suggested design parses files with a small bound in-process and the rest in a child. Its
soundness needs a bound on the stack per unit of the bound, for every input. A shape that the
scan misses has no such bound: the scan ends its runs too early, so the bound is the length of
one short run and does not grow with the input. The four holes of r7-na-4, measured with
`nesting::nesting` of a7e4d72 (the commit before their fix), at 400 to 1M units:

```
..= in let: 400: 14, 4000: 14, 40000: 14, 200000: 14, 1000000: 14
=> after attr: 400: 15, 4000: 15, 40000: 15, 200000: 15, 1000000: 15
| after struct lit: 400: 12, 4000: 12, 40000: 12, 200000: 12, 1000000: 12
| after yeet: 400: 9, 4000: 9, 40000: 9, 200000: 9, 1000000: 9
```

Each of them aborted at 200k units (r7-na-4). So a missed shape of bound 15 can take any
amount of stack, and no threshold has a margin over it. The fuzz measures of round 7 (up to
14 KB per unit) were taken at 400 units; they do not bound the same shapes at 200k.

### In-process alternatives

- `ra_ap_parser` 0.0.370 has no depth limit. Its only guard is `PARSER_STEP_LIMIT`, an
  assert against a parser that does not advance (`src/parser.rs`), which counts steps between
  tokens, not depth.
- Catching the overflow in-process is not sound: Rust's guard page handler aborts, and a
  `siglongjmp` out of a signal handler leaves locks, such as the allocator's, held.
- `stacker` style stack growth needs calls in the parser.

So the design is a child process for every parse. There is no threshold: every file that a
command parses goes to the child, so no input can abort the command through the parser.

### The child

`src/worker.rs`. The CLI (`main.rs`) calls `Index::parse_in_child(Worker::new())`. The child
is the same binary, run with the hidden argument `__parse-worker`; it is started at the first
file that a command parses, and kept for the rest of the command, so a command that parses
nothing starts none. On Linux it runs `/proc/self/exe`.

- The parent runs `outline::checked_text` (UTF-8, 4 GiB and nesting checks, so the refusal
  over `MAX_NESTING` is as before), sends the text, and gets `Outline::encode` of
  `outline::parse_text`, the same function that `outline::parse` runs. The parent stores those
  bytes as they are. Protocol: an 8-byte length and the text; a status byte, an 8-byte length
  and the outline or an error message.
- A local macro expansion is parsed in the same child, so it follows the same rule.
- If the child dies, the parent closes its pipes and waits for it. A thread reads the child's
  stderr (up to 64 KB) so that it can never block on a full pipe. The reason is `the parser
  overflowed its stack` if Rust's message is there, else the child's own `nanoanalyzer: ` line
  (such as `out of memory (allocating N bytes)`), else the signal or the exit status. The error
  is a `Refused`, so it gets the file's path: `nanoanalyzer: src/x.rs: the parser overflowed
  its stack`. The command stops, as the contract wants for any refused file.
- `ra_ap_syntax` frees trees on a thread of its own, a while after the parse. So a child may
  die freeing the tree of a file whose outline it has already sent, and the next file would be
  blamed. The parent therefore sends the file to a fresh child once if the child that died had
  parsed other files. Only a fresh child that dies on a file blames it. An outline that a
  child sends is always complete, so none is lost or wrong.
- No deadline. A deadline makes the result depend on the load of the machine, and the
  contract's time limit is kept by `MAX_NESTING`, as before.

Limits: when only freeing a file's tree overflows (not parsing it), whether the file fails can
depend on timing. Replacing the binary during a command is outside the contract on macOS, where
the child runs the path of the current executable.

### Determinism

`examples/r8_same.rs` (on the proof branches) parses each file with `outline::parse` in its own
process and with `Worker` in a child, and compares the encoded outlines:

- macOS, all 123798 `.rs` files of the cargo registry, reth-28564 and stateless (the set of
  round 7): `files 123798 bytes 1987099934 identical 123798 refused-identically 0 differ 0`.
  Every file is over any threshold here, since every file goes to the child.
- Linux, the `cost` job, paradigmxyz/reth bf41f74 and the registry of the CI build:
  `files 4292 bytes 65813793 identical 4292 refused-identically 0 differ 0`.
- `tests/index.rs` `the_parse_process_writes_the_records_of_parsing_in_process`: a store written
  by the CLI and one written by the library in-process are byte-identical (sample code, a local
  macro, a file 4000 blocks deep, invalid UTF-8).
- The matrix inputs: every cell gives the correct output or the contract's error (below).

## Findings

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| r8-na-1 | a shape that the nesting bound misses aborts the command (SIGABRT) | `a_shape_that_the_nesting_bound_misses_fails_with_one_line`, `a_macro_expansion_that_the_nesting_bound_misses_fails_with_one_line` | 8295d62 | 76caaaa |
| r8-na-2 | directories nested 300 deep (`ulimit -s 256`) or 12000 deep (default stack) abort the command | `directories_nested_over_the_limit_fail_with_one_line`, `directories_nested_to_the_limit_do_not_overflow_the_stack` | 2e1ac1c | 75b9b61 |

d6f6e7d adds both directory shapes to `tests/matrix.rs`; cee35f3 updates `docs/design.md` and
`docs/cli.md`; b952b3b makes `strip_generics` a loop (see Rejected).

### r8-na-1: a missed shape aborts the command

Defect: the nesting bound is a prediction of `ra_ap_parser`'s recursion, error recovery
included, read from tokens. Rounds 6 and 7 found 4 shapes that it missed, and each aborted the
whole command (SIGABRT), which also loses the other files of an `index` run. No parser API
limits depth, so the next missed shape would do the same.

The test forges the bound: `NANOANALYZER_TEST_FORGE_NESTING=1`, a hook of test builds only
(`#[cfg(debug_assertions)]` in `nesting::nesting`), makes every bound 1, as for a shape that
the scan misses. The test runs `index HEAD` on a repository with `src/x.rs` of 1M nested
parentheses, 1M nested blocks and 1M prefix `!`, and on a local macro whose expansion nests
100k parentheses in a function body. The expansion test checks the expansion itself: the same
file with a call of an undefined macro (no expansion) gives exit 0 on base with the hook. Each
must stop with exactly `nanoanalyzer: src/x.rs: the parser overflowed its stack`, exit 1,
empty stdout.

Command: `cargo test --locked --test index the_nesting_bound_misses`.

Test-only commit 8295d62, on base (macOS):

```
test a_shape_that_the_nesting_bound_misses_fails_with_one_line ... FAILED
test a_macro_expansion_that_the_nesting_bound_misses_fails_with_one_line ... FAILED
    "parentheses: ExitStatus(unix_wait_status(6)): \nthread '<unknown>' (76167904) has overflowed its stack\nfatal runtime error: stack overflow, aborting\n",
    "blocks: ExitStatus(unix_wait_status(6)): \nthread '<unknown>' (76168014) has overflowed its stack\nfatal runtime error: stack overflow, aborting\n",
    "prefix operators: ExitStatus(unix_wait_status(6)): \nthread '<unknown>' (76168095) has overflowed its stack\nfatal runtime error: stack overflow, aborting\n",
    "expansion: ExitStatus(unix_wait_status(6)): \nthread '<unknown>' (76167903) has overflowed its stack\nfatal runtime error: stack overflow, aborting\n",
test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 25 filtered out; finished in 20.61s
```

Linux (job `repro (8295d62, the_nesting_bound_misses)`) gives the same four aborts
(`unix_wait_status(134)`) and `cargo test exit 101`.

Fix 76caaaa: the child process above. Passing at 76caaaa, with the two tests of the child
(`cargo test --locked --test index -- the_nesting_bound_misses parse_process`):

```
test the_parse_process_writes_the_records_of_parsing_in_process ... ok
test a_shape_that_the_nesting_bound_misses_fails_with_one_line ... ok
test a_macro_expansion_that_the_nesting_bound_misses_fails_with_one_line ... ok
test a_parse_process_that_dies_after_an_outline_does_not_fail_the_next_file ... ok
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 25 filtered out; finished in 38.91s
```

`a_parse_process_that_dies_after_an_outline_does_not_fail_the_next_file` uses a second hook of
test builds, `NANOANALYZER_TEST_ABORT_AFTER_ANSWER`, which makes the child abort after each
outline it sends: every file but the first meets a dead child. The output and `--stats` must
equal a run without the hook. With the retry removed (`if fresh || true`), it fails:
`nanoanalyzer: src/f1.rs: the parse process was killed by signal 6`.

Complete: every parse of the CLI, of a file or of a macro expansion, runs in the child. The
parent runs only the token scan, the lexer of `refs` and the outline decoder, which do not
recurse.

### r8-na-2: deeply nested directories abort the command

Defect: deriving (`derive_tree`, `tree_names`, `needed_blobs`) and querying (`collect_files`,
`diff_trees`) recurse once per directory level, on the main thread. Under `ulimit -s 256`, a
row of the contract, 300 nested directories aborted every command; with the default 8 MB
stack, 12000 did (measured on base: 200 levels pass and 300 abort at 256 KB; 10000 pass and
12000 abort at 8 MB). Git itself writes and clones such trees; `git fast-import` makes one in
0.1 s.

Command: `cargo test --locked --test index directories_nested`.

Test-only commit 2e1ac1c, on 76caaaa (macOS):

```
test directories_nested_over_the_limit_fail_with_one_line ... FAILED
test directories_nested_to_the_limit_do_not_overflow_the_stack ... FAILED
    "2049 [\"index\", \"HEAD\"]: ExitStatus(unix_wait_status(0)): ",
    "2049 [\"item-diff\", \"HEAD~1\", \"HEAD\"]: ExitStatus(unix_wait_status(0)): ",
    "20000 [\"index\", \"HEAD\"]: ExitStatus(unix_wait_status(6)): \nthread 'main' (76171590) has overflowed its stack\nfatal runtime error: stack overflow, aborting\n",
    "20000 [\"item-diff\", \"HEAD~1\", \"HEAD\"]: ExitStatus(unix_wait_status(6)): \nthread 'main' (76171638) has overflowed its stack\nfatal runtime error: stack overflow, aborting\n",
    "Some(256) [\"outline\"]: ExitStatus(unix_wait_status(6)): \nthread 'main' (76171776) has overflowed its stack\nfatal runtime error: stack overflow, aborting\n",
    "Some(256) [\"symbols\"]: ExitStatus(unix_wait_status(6)): \nthread 'main' (76171824) has overflowed its stack\nfatal runtime error: stack overflow, aborting\n",
    "Some(256) [\"refs\"]: ExitStatus(unix_wait_status(6)): \nthread 'main' (76171872) has overflowed its stack\nfatal runtime error: stack overflow, aborting\n",
    "Some(256) [\"item-diff\"]: ExitStatus(unix_wait_status(6)): \nthread 'main' (76171921) has overflowed its stack\nfatal runtime error: stack overflow, aborting\n",
test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 29 filtered out; finished in 3.84s
```

Linux (job `repro (2e1ac1c, directories_nested)`) gives the same, with `134`.

Fix 75b9b61:

- `symtree::MAX_TREE_DEPTH` is 2048, git's own `core.maxTreeDepth`. Each recursive walk counts
  its depth with `symtree::deeper`, and a directory deeper than that stops the command with
  `nanoanalyzer: directories nest deeper than 2048 levels`.
- `main` runs each command on a thread with a 32 MB stack (`COMMAND_STACK`), whatever `ulimit
  -s` gives the main thread.

Passing at 75b9b61:

```
test directories_nested_over_the_limit_fail_with_one_line ... ok
test directories_nested_to_the_limit_do_not_overflow_the_stack ... ok
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 29 filtered out; finished in 5.65s
```

Margin: builds of 75b9b61 with `COMMAND_STACK` set to other sizes, run on a 2048-deep tree
under `ulimit -s 256` (`index`, `symbols`, `refs`, `item-diff`): a release build fails at 1 MB
and passes at 2 MB; a test build passes at 8 MB. Unlike the parser's, these frames do not
depend on the input, only on the depth, which is counted exactly. A query that re-derives a
damaged node restarts the count, which can stack two walks; 32 MB holds two walks 8 times over
in a release build and 2 times in a test build.

Complete: these are all the walks that recurse per directory level (a search for functions
that call themselves in `query.rs`, `symtree.rs`, `source.rs`, `store.rs`, `codec.rs` and
`main.rs` finds them and `strip_generics`; its other hits were calls of a function of the same
name in the next function, such as `Store::contains` calling `self.get`).

## Checks

On new b952b3b unless said.

- *fmt and clippy:* `cargo fmt --all --check` and `cargo clippy --all-targets --locked -- -D
  warnings` are clean, on macOS and in the Linux `suite` job.
- *suite, macOS* (`cargo test --locked`): index 31 passed; itemdiff 19 passed, 1 ignored;
  matrix 1 ignored; queries 28 passed; source 21 passed; synth_edits 1 passed.
- *suite, Linux:* index 34 passed (3 run on Linux only); itemdiff 19 passed, 1 ignored;
  queries 28 passed; source 21 passed; synth_edits 1 passed.
- *matrix, macOS* (`cargo test --release --locked --test matrix -- --ignored`): `test result:
  ok`, 59 rows (57 of round 7 and the two directory rows). With `MATRIX_BIN` set to base, the
  only failures are the new rows: `directories 2048 deep / -s 256K` and `directories 20000
  deep` in both columns give `signal 6`.
- *matrix, Linux:* all 7 jobs of new pass. Every job of base fails, each only on the new rows:
  `directories 20000 deep` gives `signal 6` in all 7 columns, and `directories 2048 deep` in
  `-s 256K`. Every other cell is as in round 7, also the 32 MB files under `ulimit -v` 128 to
  512 MB, which give `out of memory` on base and new (new names the file:
  `nanoanalyzer: src/x.rs: out of memory (allocating 409426688 bytes)` at 512 MB, the same size
  as base).
- *oom, Linux* (`proof/oom.sh`, `index` and `item-diff` of paradigmxyz/reth bf41f74 under
  `ulimit -v` 8 to 132 MB by 4 MB, then each store used again without a limit): `runs 64, bad
  0`. 8 to 36 MB give `cannot start the command thread`; 40 MB gives `crates/chainspec/src/
  spec.rs: out of memory (allocating 2184 bytes)`, raised in the child and reported with its
  path; 44 MB and up give the correct output (round 7: 52 MB). Every store left behind gives
  the clean output again.
- *scorers* (`--reth /Users/gustavo/dev/reth-28564 --stateless /Users/gustavo/dev/stateless
  --bin <release of b952b3b> --check`):
  - `bench/itemdiff/score.py`: "check passed: every commit matches the baseline: precision
    1.0000 (baseline 1.0000), recall 1.0000 (baseline 1.0000), counters unchanged";
  - `bench/queries/score.py`: "check passed: no score dropped by more than 0.005, counters
    unchanged";
  - `bench/queries/holdout/score.py`: "check passed: no hit rate dropped by more than 0.005".
- `python3 bench/itemdiff/test_score.py`: 7 tests OK.
- *real code:* `index HEAD` and `--format json item-diff C~1 C` for the last 60 first-parent
  commits of reth-28564 and stateless (60 and 59 diffs), with base and with new (b952b3b), each
  with a fresh private store: `diff -r -q` of the outputs prints nothing, stats included; every
  run exits 0 with empty stderr. The roots are `1c739cca…` (reth) and `c305a51c…` (stateless),
  as in round 7.

## Cost

Deterministic counters: every cold run of both binaries gives `blobs parsed 1400, reused 2;
nodes built 617, reused 0` on reth-28564 (Linux: `1437, 3; 623, 0` on reth bf41f74) and the
same root. New adds one process per command that parses, two pipe messages per parsed file and
one decode of each outline in the parent. A warm command parses nothing and starts no child.

Timings of a cold `index HEAD`, alternating base and new, 8 runs each, means:

| Where | load | base wall / user / sys s | new wall / user / sys s |
| --- | --- | --- | --- |
| Linux, run 49053432584 (4 CPUs) | 1.90 at start, 1.70 at end | 1.776 / 1.641 / 0.326 | 1.861 / 1.684 / 0.355 |
| Linux, run 49052918309 | 1.08, 1.37 | 1.787 / 1.649 / 0.309 | 1.865 / 1.689 / 0.331 |
| macOS reth-28564 | 6.7 at start, 5.6 at end | 2.126 / 1.345 / 0.446 | 2.164 / 1.379 / 0.463 |

On Linux, new is slower in each of the 16 pairs of the two runs: 4.4 to 4.8% more wall time
and 3.2 to 3.7% more CPU time (user plus sys). The macOS machine was not quiet; its walls overlap. Peak RSS on
Linux (`%M`, the largest of the parent and the child) is 18.2 MB, against 20.2 MB on base.

## Rejected

- *A threshold under which files parse in-process.* Not sound; see "Why not a threshold".
- *A deadline for the child.* The result would depend on the load of the machine, and no
  contract cell hangs today.
- *`strip_generics` recursion.* `item-diff` stripped generics from `<..>` wrapped container
  segments by recursion, once per wrapping. The wrapping nests with the code, so
  `MAX_NESTING` bounds it: an `impl Tr<X<..>> for <<A as B>::C ..>::C` with 580 levels, the
  most under the limit, runs on base under `ulimit -s 256` (it aborts at `-s 64`, which is
  outside the contract). Not a defect. b952b3b makes it a loop anyway, so that no content drives recursion
  in the parent; the `item-diff` outputs of the 300- and 580-level files and the 119 real diffs
  are byte-identical.
- *Freeing trees on `ra_ap_syntax`'s thread in the child.* `Parse::drop` sends each tree to a
  thread with a 2 MB stack; no public API takes the tree out of a `Parse` without that, and
  `no_salsa_async_drops` is a `--cfg` that a package cannot set for a dependency. The retry in a
  fresh child keeps a crash there from blaming the wrong file.

## Hunt after the fixes

- The child's stderr can be large (a panic with `RUST_BACKTRACE=1`): a reader thread drains it,
  so the child never blocks. Its stdin and stdout errors, `BrokenPipe` included, become the
  one-line death reason, never the parent's `BrokenPipe` exit 0.
- A parent that dies closes the child's stdin, and the child exits at the end of its input.
  `Drop` of the parent's handle closes stdin and waits, so no child outlives a command.
- `ulimit -v` applies to each process on its own, so the child has the whole limit for parsing:
  the OOM sweep works from 44 MB, where round 7 needed 52 MB.
- With `RUST_MIN_STACK` below 2 MB, the tree dropper in the child can overflow; that now ends
  in a retry or a one-line error, not an abort. The previous Limits text put it outside the
  contract; that sentence is gone.
