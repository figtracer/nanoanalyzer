# Proofs: r6-na

Round-6 verification of nanoanalyzer: the input contract for deep and large code, and a
simpler design that meets it. Branch `swarm/r6-na`, from `origin/main` 1ce581e. All local runs
use the target directories of this round only (one per commit under test) and private stores.

Local runs: macOS 26.5.1 (arm64), rustc 1.98.0. Linux runs: GitHub Actions `ubuntu-latest`,
rustc 1.100.1, git 2.56.1. The Linux proof is branch `proof/r6-na-matrix`: the commits of this
branch plus `.github/workflows/proof.yml`, which runs fmt, clippy and `cargo test --locked`,
and the matrix test once for each binary and environment, each in its own job.

Words used below: *base* is 4ca5269 (before the swarm), *tip* is 1ce581e (round 5), *new* is
87acd52 (this branch).

## Contract and matrix

The contract is the table at the end of the Limits section of `docs/design.md`. Each cell is
correct output, or one error line on stderr that starts with `nanoanalyzer: ` and exit status
1, in less than 60 s; never an abort, a crash, a panic or a hang.

`tests/matrix.rs` (commit a4ba7b7, test only) checks every cell. It is ignored by default and
runs with `cargo test --release --locked --test matrix -- --ignored --nocapture`. It builds a
repository with an empty first commit and one file `src/x.rs`, and runs `item-diff HEAD~1 HEAD`
under each environment: no limit, `ulimit -v` 128, 256, 512, 1024 and 2048 MB (Linux only),
and `ulimit -s 256`. `MATRIX_BIN` runs it against another build. Correct output is exit 0,
empty stderr, and the expected count of added items.

Legend: each cell is base/tip/new. *ok*: correct output. *err*: one error line, exit 1.
*ABRT*, *SEGV*, *KILL*: killed by SIGABRT, SIGSEGV or SIGKILL (stack overflow, `memory
allocation of N bytes failed`, or the memory of the machine). *HANG*: no exit within 60 s.
*diff*: exit 0 with other output; base predates the expansion of local macros, so it lists
other items (not a contract failure). *-*: no result, because the runner shut down while
tip ran `mods 100k` with no limit and with `ulimit -s` (on macOS that cell is SIGKILL or a
hang). An *ok* of base or tip where new gives *err* is allowed by the contract; new refuses
those inputs by design (see below).

### Linux, run [49040982659](https://github.com/figtracer/nanoanalyzer/actions/runs/49040982659)

All 7 jobs of new pass. Every job of base and tip fails.

| Input | none | v 128M | v 256M | v 512M | v 1024M | v 2048M | s 256K |
| --- | --- | --- | --- | --- | --- | --- | --- |
| normal code, 0.7 MB | diff/ok/ok | diff/err/ok | diff/ok/ok | diff/ok/ok | diff/ok/ok | diff/ok/ok | diff/ok/ok |
| parens 1k | ok/ok/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ABRT/ok/ok |
| parens 10k | ok/ok/err | ok/err/err | ok/ok/err | ok/ok/err | ok/ok/err | ok/ok/err | ABRT/ok/err |
| parens 100k | ABRT/ok/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ok/err | ABRT/ok/err | ABRT/ok/err |
| parens 1M | ABRT/HANG/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/HANG/err |
| blocks 1k | ok/ok/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ABRT/ok/ok |
| blocks 10k | ok/ok/err | ok/err/err | ok/ok/err | ok/ok/err | ok/ok/err | ok/ok/err | ABRT/ok/err |
| blocks 100k | ABRT/ok/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ok/err | ABRT/ok/err | ABRT/ok/err |
| blocks 1M | ABRT/ok/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ok/err |
| mods 1k | ok/ok/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ABRT/ok/ok |
| mods 10k | ok/ok/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ok/err |
| mods 100k | ABRT/-/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/-/err |
| mods 1M | ABRT/-/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/-/err |
| paths 1k | ok/-/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/-/ok |
| paths 10k | ok/-/err | ok/err/err | ok/ok/err | ok/ok/err | ok/ok/err | ok/ok/err | ABRT/-/err |
| paths 100k | ok/-/err | ok/err/err | ok/ok/err | ok/HANG/err | ok/ok/err | ok/ok/err | ABRT/-/err |
| paths 1M | HANG/-/err | ABRT/err/err | HANG/ABRT/err | HANG/HANG/err | HANG/HANG/err | HANG/HANG/err | ABRT/-/err |
| else-if 1k | ok/-/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/-/ok |
| else-if 10k | ok/-/err | ok/err/err | ok/ok/err | ok/ok/err | ok/ok/err | ok/ok/err | ABRT/-/err |
| else-if 100k | ok/-/err | ok/err/err | ok/ok/err | ok/ok/err | ok/ok/err | ok/ok/err | ABRT/-/err |
| else-if 1M | ABRT/-/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ok/err | ABRT/-/err |
| prefix `!` 1k | ok/-/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ABRT/-/ok |
| prefix `!` 1M | ABRT/-/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/-/err |
| binary `+` 1k | ok/-/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/-/ok |
| binary `+` 1M | ABRT/-/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ok/err | ABRT/ok/err | ABRT/-/err |
| method calls 1k | ok/-/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/-/ok |
| method calls 1M | ABRT/-/err | ABRT/err/err | SEGV/ABRT/err | ABRT/ABRT/err | ABRT/ok/err | ABRT/ok/err | ABRT/-/err |
| closures 1k | ok/-/err | ok/err/err | ok/ok/err | ok/ok/err | ok/ok/err | ok/ok/err | ABRT/-/err |
| closures 1M | ABRT/-/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/-/err |
| generic arguments 1k | ok/-/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ABRT/-/ok |
| generic arguments 1M | ABRT/-/err | ABRT/err/err | ABRT/SEGV/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/-/err |
| `\|` after `if match` 1k | ok/-/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/-/ok |
| `\|` after `if match` 1M | ABRT/-/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ok/err | ABRT/ok/err | ABRT/-/err |
| `\|` in a guard 1k | ok/-/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/-/ok |
| `\|` in a guard 1M | ABRT/-/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/ok/err | ABRT/ok/err | ABRT/-/err |
| or-pattern of 100k alternatives | ok/-/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/-/ok |
| macro call, 1M tokens | ok/-/ok | ABRT/err/err | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/-/ok |
| macro call, 1M arguments | ok/-/ok | ABRT/err/err | ok/ABRT/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/-/ok |
| local macro call, 1M tokens | ok/-/ok | ok/err/err | ok/ABRT/err | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/-/ok |
| local macro, expansion 1k deep | diff/-/ok | diff/err/ok | diff/ok/ok | diff/ok/ok | diff/ok/ok | diff/ok/ok | diff/-/ok |
| local macro call, 1500 items | diff/-/ok | diff/err/ok | diff/ok/ok | diff/ok/ok | diff/ok/ok | diff/ok/ok | diff/-/ok |
| macro call nested 1k | ok/-/ok | ok/err/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/ok/ok | ok/-/ok |
| macro call nested 10k | ok/-/err | ok/err/err | ok/ok/err | ok/ok/err | ok/ok/err | ok/ok/err | ABRT/-/err |
| macro call nested 100k | ok/-/err | ok/err/err | ok/ok/err | ok/ok/err | ok/ok/err | ok/ok/err | ABRT/-/err |
| macro call nested 1M | ABRT/-/err | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ABRT/HANG/err | ABRT/HANG/err | ABRT/-/err |
| large file, 32 MB of functions | ok/-/ok | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ok/ABRT/ok | ok/ok/ok | ok/-/ok |
| large file, 32 MB table | ok/-/ok | ABRT/err/err | ABRT/ABRT/err | ABRT/ABRT/err | ok/ABRT/ok | ok/ok/ok | ok/-/ok |

### macOS (no limit and `ulimit -s 256`)

New: `test result: ok. 1 passed` (21.5 s and 28.6 s in two runs). Base and tip: `FAILED`.
Base and tip ran with an earlier revision of `tests/matrix.rs` with the same inputs; it
differed only in how it prints an error cell and in the name of the normal input.

| Input | none | s 256K |
| --- | --- | --- |
| normal code, 0.7 MB | diff/ok/ok | diff/ok/ok |
| parens 1k | ok/ok/ok | ABRT/ok/ok |
| parens 10k | ABRT/ok/err | ABRT/ok/err |
| parens 100k | ABRT/ok/err | ABRT/ok/err |
| parens 1M | ABRT/HANG/err | ABRT/HANG/err |
| blocks 1k | ok/ok/ok | ABRT/ok/ok |
| blocks 10k | ABRT/ok/err | ABRT/ok/err |
| blocks 100k | ABRT/ok/err | ABRT/ok/err |
| blocks 1M | ABRT/ABRT/err | ABRT/ABRT/err |
| mods 1k | ok/ok/ok | ABRT/ok/ok |
| mods 10k | ok/ok/err | ABRT/ok/err |
| mods 100k | ABRT/HANG/err | ABRT/KILL/err |
| mods 1M | ABRT/KILL/err | ABRT/KILL/err |
| paths 1k | ok/ok/ok | ok/ok/ok |
| paths 10k | ok/ok/err | ABRT/ok/err |
| paths 100k | ok/ok/err | ABRT/ok/err |
| paths 1M | HANG/HANG/err | ABRT/HANG/err |
| else-if 1k | ok/ok/ok | ok/ok/ok |
| else-if 10k | ok/ok/err | ABRT/ok/err |
| else-if 100k | ABRT/ok/err | ABRT/ok/err |
| else-if 1M | ABRT/ok/err | ABRT/ok/err |
| prefix `!` 1k | ok/ok/ok | ABRT/ok/ok |
| prefix `!` 1M | ABRT/HANG/err | ABRT/HANG/err |
| binary `+` 1k | ok/ok/ok | ok/ok/ok |
| binary `+` 1M | ABRT/ok/err | ABRT/ok/err |
| method calls 1k | ok/ok/ok | ok/ok/ok |
| method calls 1M | ABRT/ok/err | ABRT/ok/err |
| closures 1k | ok/ok/err | ABRT/ok/err |
| closures 1M | ABRT/ok/err | ABRT/ok/err |
| generic arguments 1k | ok/ok/ok | ABRT/ok/ok |
| generic arguments 1M | ABRT/ok/err | ABRT/ok/err |
| `\|` after `if match` 1k | ok/ok/ok | ok/ok/ok |
| `\|` after `if match` 1M | ABRT/ok/err | ABRT/ok/err |
| `\|` in a guard 1k | ok/ok/ok | ok/ok/ok |
| `\|` in a guard 1M | ABRT/ok/err | ABRT/ok/err |
| or-pattern of 100k alternatives | ok/ok/ok | ok/ok/ok |
| macro call, 1M tokens | ok/ok/ok | ok/ok/ok |
| macro call, 1M arguments | ok/ok/ok | ok/ok/ok |
| local macro call, 1M tokens | ok/ok/ok | ok/ok/ok |
| local macro, expansion 1k deep | diff/ok/ok | diff/ok/ok |
| local macro call, 1500 items | diff/ok/ok | diff/ok/ok |
| macro call nested 1k | ok/ok/ok | ok/ok/ok |
| macro call nested 10k | ok/ok/err | ABRT/ok/err |
| macro call nested 100k | ABRT/ok/err | ABRT/ok/err |
| macro call nested 1M | ABRT/HANG/err | ABRT/HANG/err |
| large file, 32 MB of functions | ok/ok/ok | ok/ok/ok |
| large file, 32 MB table | ok/ok/ok | ok/ok/ok |

## Findings

All are cells of the matrix, reproduced by test-only commit a4ba7b7 and fixed by 87acd52.

1. **tip aborts on deep code.** `blocks 1M / none` is SIGABRT on macOS (stack overflow), and
   on Linux under `ulimit -v` 256 MB to 2 GB. Deep `!`, closures, `else if` and macro calls
   abort under `ulimit -v`. `generic arguments 1M / -v 256M` is SIGSEGV on tip (and `method
   calls 1M / -v 256M` on base).
2. **tip hangs on deep code.** `parens 1M`, `paths 1M`, `prefix ! 1M` and `macro call nested
   1M` run past 60 s with no limit (rowan builds a tree in time that grows with the square of
   its depth).
3. **tip runs out of memory on deep modules.** `mods 1M / none` is SIGKILL on macOS, and the
   Linux runner shut down during `mods 100k` with no limit and with `ulimit -s`. Each item
   holds its container path, so memory grows with the square of the nesting.
4. **tip aborts when memory runs out under `ulimit -v`.** For example `large file, 32 MB
   table / -v 512M` gives `signal 6: memory allocation of 153391824 bytes failed`, and `macro
   call, 1M arguments / -v 256M` gives `signal 6: memory allocation of 100663296 bytes failed`.

Base fails in the same ways and more: 134 SIGABRT cells, 1 SIGSEGV and 5 hangs on Linux.

## Design

New reads a bound on the nesting of a file from its tokens before it parses it
(`src/nesting.rs`). A file over `MAX_NESTING` (4096) is refused with one line that names the
file and the line, for example `nanoanalyzer: src/x.rs:1: code nests too deeply to parse
(nesting 1000009, limit 4096)`. A macro expansion over the limit does not expand. With the
nesting bounded, every stack need is bounded too, so one fixed design replaces the probing:

- Each file is parsed on a scoped thread with a 32 MB stack (`PARSE_STACK`), which also holds
  the macro matcher's step budget. The matcher runs inline.
- The tree dropper of `ra_ap_syntax` keeps its default 2 MB stack. It is started at the top of
  `main`, by dropping the parse of an empty file, so that its start cannot fail after a large
  file has used the address space.
- A failed allocation prints `nanoanalyzer: out of memory (allocating N bytes)` and exits with
  status 1 (a global allocator around `System` that calls `_exit(1)`).
- On Linux with glibc, `mallopt(M_ARENA_MAX, 1)`. glibc reserves 64 MB of address space for
  each thread's arena. An intermediate version of this branch, with a 64 MB parse stack and
  no arena setting, failed `normal code / -v 256M` with `out of memory (allocating 88 bytes)`
  where tip gave ok. With one arena and a 32 MB stack, new gives ok at 128 MB, where tip
  gives `too little address space to run (ulimit -v)`.
- Test builds optimize `ra_ap_parser`, `ra_ap_syntax` and `rowan` (`Cargo.toml`), because
  unoptimized the dropper takes 480 bytes a tree level and the deepest admitted tree did not
  fit in 2 MB (an experiment aborted with `ParseNodeDropper has overflowed its stack` on a
  tree 5006 levels deep).

Removed: `STACKS` (1 GB, 256, 64 and 16 MB tiers), `SPARE` (256 MB), `MAIN_STACK` (8 MB),
`MAIN_SPARE` (128 MB), `MATCH_STACK` (256 MB), the `MATCH_THREAD` atomic and
`expand::set_match_thread`, `fits()`, `thread_starts()`, `start_tree_dropper` with its
`RUST_MIN_STACK` setting, and the command thread (`src/main.rs`: 101 lines removed, 77 added,
most of them the allocator). Added: `MAX_NESTING`, `PARSE_STACK`, and the glibc arena
setting. The one dependence on `ra_ap_syntax` internals left is that it frees trees on a
thread with the default stack; the design relies on the default and does not change it.
`INDEX_VERSION` goes to 6.

### The bound

The bound must not be less than the depth of the tree, up to a constant factor, for any
input, and it must stay low on real code. It counts delimited groups and, in each group, the
tokens of the current run; a run is reset where every construct in the group has ended (`;`,
`,`, `=>`, attributes, and a closing brace that ends a statement). `<` opens a group unless it
compares. In a macro's token tree, only groups count, one level each. The doc comment of
`src/nesting.rs` gives the rules.

Soundness check: 69 synthetic shapes at 1000 levels each, in a release build of an experiment
crate that links `src/nesting.rs`, with the stack painted to measure use. The tree depth was
at most 2.0 times the bound (blocks: bound 1004, depth 2004; next generic arguments 1.67,
`dyn Fn` 1.5). Two shapes were under-counted in a first version, `macro_nested` and
`spaced_macro` (1000 levels of parentheses inside a macro call), with a bound of 3 and 7;
counting each `tt` group as one level fixed them, to 1003 and 1007 (depth 1003 and 1008).
Largest stack per unit of the bound: parse 1.2 KB (blocks, release, and the same with the
optimized parser in a test build); free 80 bytes per tree level. At the limit: parse at most
about 4096 x 1.2 KB = 5 MB; free at most about 2 x 4096 levels x 80 bytes = 0.7 MB, under the
dropper's 2 MB. The matcher: a local macro call of 1500 items (about 18000 of the 20000 steps)
took 11 MB of stack in release and 25 MB unoptimized. A debug build of new expands a call of
1650 items, the largest under the budget (1700 goes over and does not expand), on the 32 MB
thread.

### Real code

`src/nesting.rs` over every `.rs` file of `~/.cargo/registry/src` (122348 files), reth
(76bed73b88, 1402 files) and stateless (7df3897, 48 files), 123798 files in all:

| Set | Largest bound | File |
| --- | --- | --- |
| registry | 770 | `funty-2.0.0/src/lib.rs` (a long `+` list of trait bounds) |
| reth | 126 | `crates/engine/tree/src/tree/state_root_strategy/sparse_trie.rs` |
| stateless | 74 | `crates/zeth-mpt/src/mpt/rlp.rs` |

Next largest: 444 (`brotli` `static_dict.rs`), 400 (`test-case-core` `complex_expr.rs`), 392
(`euclid` `transform3d.rs`), 358 (`gimli` `loclists.rs`), 333 (`syn-3.0.9` `expr.rs`). Files
over 200: 157; over 300: 27; over 500: 1; over 800: 0. `MAX_NESTING` 4096 is 5.3 times the
largest. The largest real tree depth, from an earlier scan, was 326 (`typenum`).

`index HEAD` of reth-28564 and stateless with tip and new, each with a fresh store, gives the
same digests (`1c739cca…` for reth, 1400 blobs parsed; `c305a51c…` for stateless, 48 blobs
parsed), in 1.61 s (tip) and 1.62 s (new) for reth.

## Old tests changed on purpose

- `deeply_nested_code_does_not_overflow_the_stack`: 10000 parentheses are now over the limit,
  so it checks 4000. The new test `code_nested_over_the_limit_fails_with_one_line` checks the
  error for 10000, with the path and line.
- `deep_trees_are_freed_without_overflowing_the_stack`,
  `a_deep_macro_expansion_is_freed_without_overflowing_the_stack` and
  `commands_run_under_an_address_space_limit` (Linux): 5000 nested blocks are over the limit,
  so they use 4000, near it. They still check that the dropper frees the deepest trees.
- `commands_on_the_main_thread_fail_cleanly_under_an_address_space_limit` (Linux): a path of
  8000 segments is over the limit (3 units a segment), so it uses 1300.
- `outline::parse` returns `io::Result<Outline>`; the tests call `.unwrap()`.

## Checks

At 87acd52:

- `cargo fmt --all --check`: clean.
- `cargo clippy --all-targets --locked -- -D warnings`: clean, also with
  `--target x86_64-unknown-linux-gnu`.
- `cargo test --locked` (macOS): index 21 passed; itemdiff 19 passed, 1 ignored; matrix 1
  ignored; queries 28; source 21; synth_edits 1.
- Linux, job `suite` of run 49040982659: fmt and clippy clean; `cargo test --locked`: index 24
  passed (the 3 Linux-only tests included); itemdiff 19 passed, 1 ignored; matrix 1 ignored;
  queries 28; source 21; synth_edits 1.
- Matrix: on Linux all 7 jobs of new pass; on macOS `test result: ok. 1 passed`.
- `python3 bench/itemdiff/score.py --check`, `bench/queries/score.py --check` and
  `bench/queries/holdout/score.py --check`, with `--reth /Users/gustavo/dev/reth-28564`,
  `--stateless /Users/gustavo/dev/stateless` and the release binary of 87acd52: exit 0 each,
  "check passed"; itemdiff precision 1.0000, recall 1.0000, counters unchanged; queries
  counters unchanged.
- `python3 bench/itemdiff/test_score.py`: 7 tests OK.

## Rejected

- A parse thread sized from the measured depth. The matcher needs a stack of its own size
  whatever the depth, and the bound is needed anyway to refuse inputs that take minutes to
  build, so a fixed stack is simpler.
- Keeping deep inputs that tip parsed (`else if` 1M, `binary +` 1M, method calls 1M with no
  limit). Tip parses them only in some environments (they abort on base, and on tip under
  `ulimit -v` 256 and 512 MB); the deepest real file has a bound of 770; and a clean error in
  every environment is the contract.
- A `PARSE_STACK` under 32 MB. The matcher's step budget takes up to about 28 MB in a test
  build.
- Expecting correct output for the 1M-token macro calls under `ulimit -v` 128 and 256 MB. Such
  a 2 MB call has a peak memory footprint of 166 MB (tip) and 169 MB (new) on macOS, so a low
  limit gives `out of memory`, as for a large file.
