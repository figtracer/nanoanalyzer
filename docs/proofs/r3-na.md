# Proofs: r3-na

Round-3 verification of nanoanalyzer after rounds 1 and 2 were merged. Branch: `swarm/r3-na`,
from `origin/main` 03763ec. All runs use target directories of this branch only and private
stores. To reproduce a finding, check out its test-only commit and run its test, then do the
same at the fix commit:

```sh
git checkout <commit>
cargo test --locked --test <file> <test>
```

Each test-only commit was checked out in a separate worktree with its own target directory,
and its test run there, then the same at the fix commit. The outputs below come from that run.
Each test-only commit touches only its test file.

## Round-2 fixes re-checked

- **r2-na-4 (1 GB command thread).** The stack is address space only. Cold `index HEAD` with a
  release build, maximum resident set size: reth 49.5 MB at 376ac1d and 49.1 MB at 03763ec;
  stateless 9.1 MB and 9.3 MB. macOS does not support `ulimit -v`: `setrlimit failed: invalid
  argument`, and the limit stays `unlimited`, so the behavior under an address-space limit was
  not observed here (see "Not proven"). The fix is incomplete: `ra_ap_syntax` frees trees on a
  thread of its own with a 2 MB stack (r3-na-4).
- **r2-na-3 (matcher thread and copies).** The two copy removals give the same expansions. A
  harness built `src/expand.rs` of 376ac1d and of the tip into one binary, found every
  `macro_rules!` and every call of a macro of that name, and compared both expansions of each
  (call, definition) pair, with debug assertions on:
  - stateless and reth (`git ls-files '*.rs'`): 573 pairs, 561 expanded, 0 differ;
  - the 3527 crates in `~/.cargo/registry/src` (122320 files, 26395 `macro_rules!`): 396029
    pairs, 295901 expanded (108 MB of text), 0 differ, no panic.
  A quadratic part was left: a rule that fails after a long repetition (r3-na-3).
- **r2-na-2 (`checked_sub`).** Correct. The other subtractions and indexing on parse paths
  were read: in `ident_uses` every `j - 1`, `j - 2`, `k - 1`, `m - 1` is guarded by `>= 1` or
  `>= 2`, and the walk stops at `m == 0`; in `src/query.rs`, `path[0]` and `parts[..len - 1]`
  index the result of `split`, which is never empty, `full[full.len() - len..]` is guarded by
  `full.len() >= len`, `all.get(l - 1)` takes 1-based lines from `line_of`, and `split_path`
  slices at ASCII bytes; in `src/expand.rs`, `toks[end - 1]` runs only with `end > pos` or
  after `end == pos ||`. The sweep below ran with overflow checks on and met no panic. The
  walk back from `>` was quadratic, though (r3-na-2).
- **r2-na-1 (multi-root prefetch).** Correct with overlapping roots: in a blobless clone of
  stateless, with all 60 outline records of `7df3897~10` and `7df3897` damaged, `item-diff`
  between them gave the same 62 lines as a full clone, with one `git rev-list` and one fetch;
  a second run fetched nothing. `rev-list` lists an object shared by two roots once. But each
  read of a damaged outline after the prefetch walked the trees again (r3-na-1).

## Robustness sweep

A harness on the library (`outline::parse`, `Outline::encode` and `decode`, a second parse for
determinism, `Names::of_outline`, `diff_outlines` against the original both ways and against
itself, and `ident_lines` and `ident_uses` for up to 7 names of each input), on a 1 GB stack thread,
with overflow checks and debug assertions on. Inputs come from 21 real files of reth and
stateless (315 B to 90 KB):

| Kind | Inputs | Panics | Round trip | Not deterministic | Self-diff | Max time |
| --- | --- | --- | --- | --- | --- | --- |
| truncated (60 prefix lengths per file) | 1260 | 0 | 0 | 0 | 0 | 0.019 s |
| byte flips (60 per file, 1 to 8 bytes) | 1260 | 0 | 0 | 0 | 0 | 0.019 s |
| unbalanced delimiters | 924 | 0 | 0 | 0 | 0 | 0.018 s |
| Unicode, BOM, CR only, CRLF, NEL, U+2028, NUL, bad UTF-8 | 840 | 0 | 0 | 0 | 0 | 0.037 s |
| long lines, identifiers, lists, nesting (40 crafted) | 40 | 0 | 0 | 0 | 0 | see below |

The same 4284 mutants and 37 long inputs were committed over their originals in one
repository, and the release CLI ran `index`, `item-diff HEAD~1 HEAD` (text and JSON), `defs`
and `refs` of 13 names, 5 qualified `refs`, `symbols` and `outline`: all exit 0, nothing on
stderr. `item-diff` reported 4237 files.

Long inputs, release CLI `index` on a fresh store, before the fixes: 38 of 40 took under
1.1 s, and the most memory was 421 MB. The costly ones:

- 200 calls of a local macro whose first rule fails after a 5000-token repetition (1 MB):
  48.3 s. r3-na-3; 0.93 s after the fix.
- `refs X::t` on 100000 `a>::t;` (700 KB): 15.4 s. r3-na-2; 0.04 s after the fix.
- A path of 50000 segments: 6.8 s. A path nests one level per segment, the documented
  quadratic cost of deep nesting in rowan. Now stated in `docs/design.md`.
- 3000 nested `mod` blocks (30 KB): 0.2 s but 421 MB. Memory grows with the square of the
  depth: 1500 levels 110 MB, 3000 levels 421 MB, 4500 levels 922 MB and a 39 MB outline
  record. Each item stores its whole container path. Not fixed: it needs a new outline format
  for a case that no real code has. Now stated in `docs/design.md`.

The expansion comparison harness, run on the long inputs on a 1 GB thread, aborted with
"thread 'ParseNodeDropper' has overflowed its stack", which led to r3-na-4.

## Determinism

- stateless `7df3897` and reth `76bed73b88`, `index HEAD` into two fresh stores: byte-identical
  store trees (132 and 2634 files), same digests.
- `index` of `HEAD~10`, `HEAD~3`, `HEAD~7`, `HEAD` into one store, and of the same revisions in
  the reverse order into another: byte-identical stores (274 and 3379 files), the same four
  digests, and every record of the single-revision store is in both, byte for byte.
- The sweep repository (4321 files of mutants): two fresh stores identical (4280 files); built
  `HEAD~1` then `HEAD` and `HEAD` then `HEAD~1`: identical (4313 files), and a superset of the
  single-revision store.
- A blobless clone of stateless, the four revisions in the first order: byte-identical to the
  full-clone store (274 files).

0 differences.

## r3-na-1: each read of a damaged outline walks the trees again in a partial clone

**Defect.** r2-na-1 made `item-diff` and the queries prefetch all the outlines they will read,
and made `Index::outline` prefetch a missing outline before it parses it. The second prefetch
did not know that the first one had already made the blob local, so it ran
`git rev-list --objects --missing=print` over every derived root again, once per damaged
outline. The fetch count stayed at one, but the work grew with the number of damaged outlines
times the size of the tree: 81 tree walks for an `item-diff` of 40 changed files (80
outlines).

**Test.** `damaged_outlines_are_listed_as_missing_once_per_command` in `tests/source.rs`: a
full clone fills the store, every outline record is emptied, and the blobless clone runs each
command with `GIT_TRACE`, which logs each `git rev-list`.

Test-only commit af13c08:

```text
test damaged_outlines_are_listed_as_missing_once_per_command ... FAILED
    "[\"item-diff\", \"HEAD~3\", \"HEAD~2\"]: 11 tree walks, want 1",
    "[\"symbols\", \"HEAD~2\", \"f\"]: 6 tree walks, want 1",
    "[\"defs\", \"HEAD~2\", \"f2_3\"]: 2 tree walks, want 1",
    "[\"refs\", \"HEAD~2\", \"f2_3\"]: 3 tree walks, want 2",
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 20 filtered out; finished in 1.76s
```

**Fix.** Commit c438bc2. `Index` remembers the blobs that `prefetch_outlines` made local and
skips them later. `docs/design.md` states it.

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 20 filtered out; finished in 1.67s
```

**Completeness.** All `rev-list` runs go through `ObjectSource::prefetch`, called from
`prefetch_tree` (once per derived root or damaged node), `prefetch_outlines` (now once per set
of new blobs), and `refs` (once, for the blobs it reads lines from). The output does not
change: the set only skips blobs that a successful prefetch has made local.

## r3-na-2: qualified refs walk to the start of the file after each unclosed `>::`

**Defect.** For `refs Type::name`, a use after `>::` takes its segment from before the `<`
that the `>` closes, and `ident_uses` walked back token by token to find it. A `>` that closes
nothing, as in broken code or `a > ::t`, sent each walk to the start of the file, so the time
grew with the square of the file: `refs X::t` on a 700 KB file of `a>::t;` took 15.4 s in a
release build.

**Test.** `uses_after_a_closing_angle_are_read_in_linear_time` in `tests/queries.rs`:
`ident_uses` on 50000 `a>::t;`, with a 20 s deadline.

Test-only commit 9b9ec5a:

```text
thread 'uses_after_a_closing_angle_are_read_in_linear_time' (60298115) panicked at tests/queries.rs:724:10:
ident_uses took over 20 s: Timeout
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 27 filtered out; finished in 20.01s
```

**Fix.** Commit 4701d5f. One forward pass with a stack finds the `<` of every `>`, once per
file, when the first `>::` use is met. A `>` after `-` is not a bracket and stands for itself,
as in the walk.

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 27 filtered out; finished in 0.10s
```

**Completeness.** The walk stopped at the nearest `m` where the count of `>` minus `<` over
`m..=p` is zero; between `m` and `p` the depth never falls below that of `m`, so no stray `>`
pops `m` off the stack, and the forward pass pairs `p` with the same `m`; with no such `m`,
both give none. A harness compared the old function (from 03763ec) with the new one for every
identifier that follows `::` in each file, plus `t`: stateless and reth, 1450 files, 38520
names, 177709 uses, 0 differ; the 4284 sweep mutants, 142215 names, 607167 uses, 0 differ; a
quarter of the cargo registry under 300 KB, 30414 files, 682027 names, 4094753 uses
(2850708 path uses), 0 differ.

## r3-na-3: a rule that fails after a long repetition takes quadratic time

**Defect.** When a `macro_rules!` rule fails after a long repetition, the matcher backs off one
iteration at a time and tries the rest of the rule at each count. At each count it built the
list of every iteration's bindings, so the work grew with the square of the repetition. The
step budget counts match steps, not this work, so it did not bound it. Each call has its own
budget: a 1 MB file of 200 calls of 5000 tokens to a macro whose first rule is
`($($t:tt)* ;)` took 48.3 s to index in a release build, and every command derives the whole
tree. The matcher also cloned every binding's text at each step.

**Test.** `a_rule_that_fails_after_a_long_repetition_takes_linear_time` in
`tests/itemdiff.rs`: 100 calls of 2500 tokens, each failing the first rule at its end and
expanding by the second, with a 20 s deadline and the 100 generated `fn y`.

Test-only commit 990c36d:

```text
thread 'a_rule_that_fails_after_a_long_repetition_takes_linear_time' (60301225) panicked at tests/itemdiff.rs:688:10:
the outline took over 20 s: Timeout
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 19 filtered out; finished in 20.01s
```

**Fix.** Commit fe05ea7. A repetition binds its iteration list as it is (`Bind::Seq`, a shared
linked list), and the lists are built once, after the whole call has matched. Bound texts are
shared (`Rc<str>`). A clone of the bindings at each step then copies one pointer per name.

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 19 filtered out; finished in 0.99s
```

**Completeness.** The control flow and the step count do not change, only how bindings are
held, so the same rules match. Built once, a list holds, for each iteration in order, that
iteration's binding of the name or an empty list, as before. The expansion harness compared
376ac1d with the fix: stateless and reth 573 pairs, the cargo registry 396029 pairs and 295901
expansions, 0 differ. The 1 MB file takes 0.93 s after the fix. All scorers are unchanged.

## r3-na-4: `ra_ap_syntax` frees deep trees on a thread with a 2 MB stack

**Defect.** `Parse::drop` in `ra_ap_syntax` sends the tree to a thread, `ParseNodeDropper`,
which it starts on first use with the default stack size, and freeing a tree recurses with its
depth. The thread sleeps 100 ms between batches. A tree that is parsed and used while it
sleeps is freed there, since that thread then holds the last reference. So a deep file after
another file aborted the command, although r2-na-4 runs the command on a 1 GB stack. Release
CLI, `index HEAD` of a repository with a small file, a file of 20000 nested blocks and three
larger files:

```text
thread 'ParseNodeDropper' (59976722) has overflowed its stack
fatal runtime error: stack overflow, aborting
```

3 runs of 3 aborted.

**Test.** `deep_trees_are_freed_without_overflowing_the_stack` in `tests/index.rs`: a small
file, ten files of 5000 nested blocks (they parse within one sleep in a debug build) and a
large file that keeps the run going.

Test-only commit f11addb:

```text
thread 'deep_trees_are_freed_without_overflowing_the_stack' (60304174) panicked at tests/index.rs:1169:5:
ExitStatus(unix_wait_status(6)):
thread 'ParseNodeDropper' (60304252) has overflowed its stack
fatal runtime error: stack overflow, aborting
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 18 filtered out; finished in 0.54s
```

With the debug build at this commit, 3000, 6000 and 10000 levels aborted 5 runs of 5;
20000 levels parse too slowly in a debug build to hit the window.

**Fix.** Commit 40ecf8c. Before the command thread starts, `main` sets `RUST_MIN_STACK` to
1 GB, frees an empty tree so that `ra_ap_syntax` starts its thread with that stack, and puts
the variable back. A git wrapper on `PATH` logged `RUST_MIN_STACK` as unset in all 12 git
children of three runs, and as the caller's value in all 4 of a run where the caller set it.
If a probe thread with a 1 GB stack cannot start, the variable is not set, so the dropper keeps
the default stack instead of `ra_ap_syntax` panicking on a failed start. `docs/design.md`
states it.

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 18 filtered out; finished in 1.03s
```

The release repro then exits 0 in 3 runs of 3. Maximum resident set size of a cold reth
`index` stays 49 MB.

**Limit.** It relies on std reading `RUST_MIN_STACK` when a thread is started with the default
size, which is documented std behavior. Library users that parse on their own threads still
get the dropper's default stack, as before.

## Not proven

- **Thread start failure in `main`.** If the 1 GB command thread cannot start, `main` prints
  the error and exits 1. It does not fall back to the main thread, which holds all but deeply
  nested code, so under a tight address-space limit (`ulimit -v` below about 1.1 GB on Linux,
  or strict overcommit) every command would fail where 376ac1d worked. macOS refuses
  `RLIMIT_AS`, and the Docker daemon here did not start, so no failing test could be run.
  Repro to run on Linux: `(ulimit -v 1000000; nanoanalyzer -C <repo> index HEAD)`. The matcher
  thread in `src/expand.rs` already falls back to the caller's thread.

## Rejected

- Memory and record size quadratic in the nesting of `mod` blocks, impls and bodies (4500
  levels, 45 KB: 0.9 GB, 39 MB record). Each item stores its full container path by design of
  the outline format; no real code nests this deep. Documented in `docs/design.md`.
- A 50000-segment path takes 6.8 s to index: the documented quadratic cost of nesting in
  rowan. Documented in `docs/design.md`.

## Checks

At c940e91 plus this file:

- `cargo fmt --all --check`: clean.
- `cargo clippy --all-targets --locked -- -D warnings`: clean.
- `cargo test --locked`: index 19 passed; itemdiff 19 passed, 1 ignored; queries 28 passed;
  source 21 passed; synth_edits 1 passed.
- `python3 bench/itemdiff/score.py --check`, `bench/queries/score.py --check` and
  `bench/queries/holdout/score.py --check`, with `--reth`, `--stateless` and the release binary
  of this branch: exit 0 each, "check passed"; itemdiff precision 1.0000, recall 1.0000,
  counters unchanged.
- `python3 bench/itemdiff/test_score.py`: 7 tests OK.
- `SYNTH_SAMPLES=40 cargo test --release --locked --test synth_edits`: 1 passed in 9.63 s; 40
  edit kinds, 5313 cases, 84 skipped for syntax errors.
