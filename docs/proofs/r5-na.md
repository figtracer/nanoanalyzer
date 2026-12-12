# Proofs: r5-na

Round-5 verification of nanoanalyzer after round 4 was merged. Branch: `swarm/r5-na`, from
`origin/main` 9f93909. All local runs use the target directories of this branch only and private
stores. Old binaries were built in their own target directories: a shared target directory let
cargo reuse one commit's build for another (checked with `cmp` and the `.d` file).

Local runs: macOS 26.5 (arm64). Linux runs: GitHub Actions `ubuntu-latest`, rustc 1.100.1, git
2.56.1, glibc 2.43. Each Linux proof is a branch `proof/r5-na-*` that adds
`.github/workflows/proof.yml` (and for the sweeps, the scripts under `.github/r5/`) to the commit
under test.

Words used below: *pre* is f11addb (before round 3, one 1 GB command thread), *tip* is 9f93909
(round 4), *fix* is this branch.

## Sweeps under `ulimit -v`

`.github/r5/r5diag.sh` runs, for each limit, with a fresh store, `index HEAD`,
`item-diff HEAD~10 HEAD`, `defs HEAD <name>` and `refs HEAD <name>` on a shallow clone of
paradigmxyz/stateless (b7c1466) and paradigmxyz/reth (bf41f74), and `index HEAD` on two
synthetic repositories: *deep* (a fn of 5000 nested blocks, a macro whose expansion is 5000
blocks deep, and 20000 small fns) and *deepp* (a path of 40000 segments). Each output is
compared with the same binary's unlimited run. Release builds.

Tip against pre, run [49025965763](https://github.com/figtracer/nanoanalyzer/actions/runs/49025965763)
(branch `proof/r5-na-diag`; 50 MB steps up to 2.5 GB, 10 MB steps from 2.01 to 2.29 GB, and
for *deep* 5 MB steps up to 200 MB). "Fail" means an abort, a panic or death by a signal, not a
one-line error:

| Repository | pre at or above 2 GB | tip at or above 2 GB | tip below 1.1 GB |
| --- | --- | --- | --- |
| reth | all pass | abort at all 13 limits from 2120000 to 2240000 KB | fail at 11 of 27 limits; pre gives a one-line error at all |
| stateless | all pass | abort at 2110000, 2170000, 2180000 KB | fail at 5 of 27 |
| deep | all pass | abort at 2150000, 2170000, 2180000, 2200000, 2260000, 2270000 KB | fail at 40 of 48 |

Each abort at 2 GB and above printed `memory allocation of N bytes failed` and exited with
status 134. Run [49027333368](https://github.com/figtracer/nanoanalyzer/actions/runs/49027333368)
(`proof/r5-na-diag-fix`, 10 MB steps) shows the same, and in the main-thread range of tip also
`thread 'main' panicked at .../ra_ap_syntax-0.0.370/src/lib.rs:234:22: called
Result::unwrap()` (the tree thread did not start; *deepf* at 22000 KB) and SIGSEGV with no message
(*deepf* at 10000 and 24000 to 28000 KB; *deepf* is *deep* without the macro and the 20000
fns). Below 1.06 GB, pre gives `nanoanalyzer: Resource temporarily unavailable (os error 11)`
at every limit of that run (879 commands).

Pre is not clean either: run 49027333368 (10 or 20 MB steps) shows it failing without a one-line
error at some limits from 1060000 to 1160000 KB on every repository (stateless at 1060000,
1070000 and 1120000; reth at all six limits from 1060000 to 1160000), just above the limit where
its one 1 GB stack fits. That window is the same defect in pre's form.

## r5-na-1: commands abort just above each limit where the stacks fit

**Defect.** `main` took the largest stack (1 GB, 256, 64 or 16 MB) for which two threads could
start, and kept no address space for anything else. Just above each such limit, the heap had
almost no room: glibc could not reserve the 64 MB arena of the command thread, fell back to one
`mmap` per allocation, and the command aborted with `memory allocation of N bytes failed`. From
2.11 to 2.27 GB this happened where pre ran every command (table above): a regression of round 3
and 4. The macro matcher's 256 MB thread, started whenever it fit, took the same room.

**Test.** `commands_keep_room_for_the_heap_under_an_address_space_limit` in `tests/index.rs`
(Linux only): `index HEAD` of 20000 small fns under every limit from 2000000 to 2400000 KB in
20 MB steps must give the digest of an unlimited run.

```sh
cargo test --locked --test index commands_keep_room_for_the_heap_under_an_address_space_limit
```

Test-only commit 17a4ac5, branch `proof/r5-na-1-test`
([run 49030301959](https://github.com/figtracer/nanoanalyzer/actions/runs/49030301959)):

```text
thread 'commands_keep_room_for_the_heap_under_an_address_space_limit' (2922) panicked at tests/index.rs:1329:5:
    "ulimit -v 2120000: ExitStatus(unix_wait_status(134)): memory allocation of 40 bytes failed\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
    "ulimit -v 2140000: ExitStatus(unix_wait_status(134)): memory allocation of 152 bytes failed\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
    "ulimit -v 2160000: ExitStatus(unix_wait_status(134)): memory allocation of 40 bytes failed\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
    "ulimit -v 2180000: ExitStatus(unix_wait_status(134)): memory allocation of 72 bytes failed\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
    "ulimit -v 2200000: ExitStatus(unix_wait_status(134)): memory allocation of 72 bytes failed\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
test commands_keep_room_for_the_heap_under_an_address_space_limit ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 21 filtered out; finished in 29.96s
```

**Fix.** Commit 4294a86. A stack size is taken only if two stacks of it fit with `SPARE`
(256 MB) left over, and a thread of that size starts. The matcher gets its thread only if its
256 MB fit beside them and `SPARE` too (`expand::set_match_thread`); otherwise it runs on the
command thread. The probe reserves and frees blocks with the allocator (`fits`) instead of
starting threads: each probe thread that allocates makes glibc reserve an arena of 64 MB or
more, which stays reserved, so thread probes ask for much more than they measure. Branch
`proof/r5-na-1-fix`
([run 49030305880](https://github.com/figtracer/nanoanalyzer/actions/runs/49030305880)):

```text
test commands_keep_room_for_the_heap_under_an_address_space_limit ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 21 filtered out; finished in 25.54s
```

**Why 256 MB.** Run [49029080408](https://github.com/figtracer/nanoanalyzer/actions/runs/49029080408)
(`proof/r5-na-diag-alloc`) swept the fix with `SPARE` of 128, 256, 384 and 512 MB (and half of
it for the main thread), 10 MB steps up to 2.6 GB (reth 20 MB):

- 128 MB: aborts remain (stateless at 170000 to 190000, 660000 and 2250000 KB; deep in five
  windows up to 2300000 KB), and both new tests fail.
- 256 MB: stateless, reth and deep give the digest at every limit from 150 MB (reth 160 MB)
  and a one-line error below; the whole `index` suite of that draft passes (23 tests).
- 384 and 512 MB: as clean, but r4-na-1's test fails at 400000 KB: no stack size fits there,
  and the 5000-deep expansion overflows the 8 MB main thread in a debug build.

**Limit.** Stated in `docs/design.md`: a command whose heap outgrows the room left still aborts,
smaller stacks hold less deeply nested code, and a matcher on the command thread can overflow it
on a long call.

## r5-na-2: on the main thread, commands die by a signal instead of failing cleanly

**Defect.** When no stack size fit, the command ran on the main thread (8 MB) with no room kept
for the heap, and `ra_ap_syntax` started its tree thread lazily with the 2 MB default stack, or
panicked if it could not start it. So at the lowest limits, where pre gave a one-line error, tip
panicked or died by SIGSEGV (*deepf* in the sweeps above). And `RUST_MIN_STACK` was not made
consistent with the main thread: a tree that the main thread parses could overflow the tree
thread. Nested blocks need more stack to parse than to free, so they overflow the main thread
first; a long path parses iteratively but nests the tree, so it parses on 8 MB and overflows
the 2 MB tree thread when freed. The test-only run below shows this.

**Test.** `commands_on_the_main_thread_fail_cleanly_under_an_address_space_limit` in
`tests/index.rs` (Linux only): a local macro expands to a fn whose body is a path of 8000
segments. The expansion's tree is always freed on the tree thread (see r4-na). Every limit from
40 to 280 MB in 40 MB steps must give the digest of an unlimited run or one error line with exit
status 1, and the command must run at one limit at least.

```sh
cargo test --locked --test index commands_on_the_main_thread_fail_cleanly_under_an_address_space_limit
```

Test-only commit fd21032 (on the r5-na-1 fix), branch `proof/r5-na-2-test`
([run 49031034852](https://github.com/figtracer/nanoanalyzer/actions/runs/49031034852)):

```text
    "ulimit -v 40000: ExitStatus(unix_wait_status(134)): thread 'ParseNodeDropper' (2961) has overflowed its stack\nfatal runtime error: stack overflow, aborting",
    "ulimit -v 80000: ExitStatus(unix_wait_status(134)): thread 'ParseNodeDropper' (2976) has overflowed its stack\nfatal runtime error: stack overflow, aborting",
    ...
    "ulimit -v 280000: ExitStatus(unix_wait_status(134)): thread 'ParseNodeDropper' (3080) has overflowed its stack\nfatal runtime error: stack overflow, aborting",
test commands_on_the_main_thread_fail_cleanly_under_an_address_space_limit ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 22 filtered out; finished in 78.03s
```

All 7 limits failed this way. The same test on 17a4ac5 (no fix at all), branch
`proof/r5-na-2-test-base` ([run 49031043390](https://github.com/figtracer/nanoanalyzer/actions/runs/49031043390)),
fails at 40000 to 200000 KB with `memory allocation of N bytes failed`.

**Fix.** Commit 8177f1f. On the main thread, the tree thread gets 8 MB, the main thread's default
stack, and only if 8 MB and `MAIN_SPARE` (128 MB) fit and the thread starts; the matcher gets its
thread only if 256 MB more fit. Otherwise the command stops with
`nanoanalyzer: too little address space to run (ulimit -v)` and exit status 1, before any tree
is parsed, so `ra_ap_syntax` cannot panic. Branch `proof/r5-na-2-fix`
([run 49031038781](https://github.com/figtracer/nanoanalyzer/actions/runs/49031038781)):

```text
test commands_on_the_main_thread_fail_cleanly_under_an_address_space_limit ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 22 filtered out; finished in 42.55s
```

**Limit.** 8 MB is the default `ulimit -s`; a larger main stack parses deeper code than the tree
thread can free. Stated in `docs/design.md`.

## The fix under the same sweeps

Run [49030336703](https://github.com/figtracer/nanoanalyzer/actions/runs/49030336703)
(`proof/r5-na-diag-final`, on 092217d, whose `src` and `docs` are identical to 8177f1f; release
build as shipped): stateless and deep in 10 MB steps from 10 MB to 2.6 GB, reth in 20 MB steps.

| Repository | one-line error | digest at every limit |
| --- | --- | --- |
| stateless (4 commands) | 10 to 140 MB | 150 MB to 2.6 GB |
| reth (4 commands) | 20 to 140 MB | 160 MB to 2.6 GB |
| deep | 10 to 140 MB | 150 MB to 2.6 GB |

The *deepp* jobs (path of 40000 segments, release) of this run and of run 49029080408 did not
finish within the time of this round and were cancelled; no result is claimed for them. The
same shape at 8000 segments is covered by the r5-na-2 test, in a debug build.

Every error line was `nanoanalyzer: too little address space to run (ulimit -v)`. No limit
aborted or died by a signal, including pre's window at 1.06 to 1.16 GB.

## Whole-tool regression check against 4ca5269

Release builds of 4ca5269 (*base*) and 9f93909, each with its own store, on the local clones
`/Users/gustavo/dev/stateless` (7df3897) and `/Users/gustavo/dev/reth-28564` (76bed73b88).
Scripts: `item-diff` text output for each of the last 60 first-parent commits against its first
parent; `defs` and `refs` text output for 100 names per repository (seed 5: 60 names that follow
`fn`, `struct`, `enum`, `trait`, `type`, `const`, `static`, `mod` or `macro_rules!`, and 40 other
identifiers of 3 or more characters), at `HEAD`.

**item-diff.** stateless has 60 commits only; the root commit fails on both (`unknown revision
...^1`). Of the 59 other pairs, 57 are identical; of 60 reth pairs, 54. The 8 differing commits
(stateless edc6685645, ed189a5193; reth 79d0f92910, 39e8ad91c0, f2c825f6f3, 10c6cf5e77,
cd11b491db, 24e12da9b9) differ by these entries, each matched to a documented cause:

| Cause | Entries |
| --- | --- |
| na-itemdiff-3: items generated by a local macro are added, `(from a macro call)` | 332 |
| na-itemdiff-4: a `+`/`-` pair across files becomes one `>` move | 234 |
| na-itemdiff-2: signature text without the space after a generic `<` and the comma before `>` | 28 |
| na-itemdiff-3: removals of items that a local macro now generates are gone | 4 |
| na-itemdiff-9: the `(may now be macro-generated)` hint is gone for a macro the file never calls | 1 |
| na-itemdiff-6 and -10: rustfmt's braces around a match arm are no body change | 1 |
| na-itemdiff-7: rustfmt's `;` after `return Ok(())` is no body change | 1 |
| summary line, follows from the entries above | 5 commits |

No base entry is lost without one of these causes, and no tip entry is unexplained.

**defs.** 175 of 200 outputs are identical. In the 25 others, every base hit is still listed
(none lost), and the differences are 31 new field and variant hits and 3 new hits for items inside
fn bodies (na-queries-1: a `static LOCK` and two nested `fn rec`), and 4 outputs where trait impl
items now come after the trait's item and inherent items (na-queries-6; order only). All are
improvements.

**refs.** 200 of 200 outputs are identical.

## Rejected and not pursued

- *The probe in round 4 was inaccurate.* It was accurate for what it measured, two stacks at
  once, but nothing else; that is r5-na-1.
- *`unknown revision` when git itself fails.* `GitSource::resolve_tree` reports any failure of
  `git rev-parse` as an unknown revision. Tip showed ``unknown revision `HEAD` `` at 10 MB
  (stateless, reth) and 20 MB (reth), where git could not run. With the fix, the limit check
  stops first at those limits. Other git failures there are rare and out of this round's scope.
- *SIGSEGV with no message in the main-thread range.* Seen on tip and on a draft of the fix at a
  few low limits: the main stack cannot grow when the address space is used up, which is out of
  memory in another form. With `MAIN_SPARE` none was seen in the final sweeps.

## Checks

At 8177f1f plus this file:

- `cargo fmt --all --check`: clean.
- `cargo clippy --all-targets --locked -- -D warnings`: clean, also with
  `--target x86_64-unknown-linux-gnu`.
- `cargo test --locked` (macOS): index 20 passed; itemdiff 19 passed, 1 ignored; queries 28;
  source 21; synth_edits 1.
- Linux, branch `proof/r5-na-suite` on 8177f1f
  ([run 49031505202](https://github.com/figtracer/nanoanalyzer/actions/runs/49031505202)): fmt and
  clippy clean; `cargo test --locked`: index 23 passed (the 3 Linux-only tests included);
  itemdiff 19 passed, 1 ignored; queries 28; source 21; synth_edits 1.
- `python3 bench/itemdiff/score.py --check`, `bench/queries/score.py --check` and
  `bench/queries/holdout/score.py --check`, with `--reth /Users/gustavo/dev/reth-28564`,
  `--stateless /Users/gustavo/dev/stateless` and the release binary of 8177f1f: exit 0 each,
  "check passed"; itemdiff precision 1.0000, recall 1.0000, counters unchanged.
- `python3 bench/itemdiff/test_score.py`: 7 tests OK.
