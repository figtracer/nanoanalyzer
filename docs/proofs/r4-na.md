# Proofs: r4-na

Round-4 verification of nanoanalyzer after round 3 was merged. Branch: `swarm/r4-na`, from
`origin/main` 47b70e2. All local runs use the target directories of this branch only and
private stores.

Local runs: macOS 26.5 (arm64), cargo and rustc 1.98.0. Linux runs: GitHub Actions
`ubuntu-latest`, rustc 1.100.1, git 2.56.1. Each Linux proof is a branch that adds
`.github/workflows/proof.yml` to the commit under test and runs only the named test.

## Round-3 fixes re-checked

- **r3-na-1 (one tree walk per command).** Correct. The set of prefetched blobs belongs to one
  `Index`, and the CLI makes one `Index` per process, so nothing is kept across commands. A blob
  enters the set only after `prefetch` returns without error, and `prefetch` only fetches blobs
  that `rev-list --missing=print` lists under the derived roots. A blob that a later read finds
  missing still reads through git's lazy fetch, as it did before the set existed, so a stale
  entry costs time, not a wrong result. Queries only ask for blobs of derived trees.
- **r3-na-2 (linear `>::` walk-back).** Correct. The forward pass pairs each `>` with the same
  `<` as the old walk: the walk stops at the nearest `m` where `m..=p` holds as many `<` as
  `>`, and every proper prefix of that range then holds more `<` than `>`, so it nests and the
  stack has `m` on top at `p`. With no such `m`, the stack is empty at `p`. `->` is neutral in
  both. On a file with `A::<B<C>>::x`, `<A<B<C>> as T>::x`, `A<B<C>>::x`, `d >>= 2`,
  `|q: u8| -> Vec<u8> { E::<F<G>>::x() }`, `p < q { r >>= 1 } I::<J>::x`,
  `K::<fn() -> u8>::x` and `L::<M<N<O>>>::x`, `refs X::x` for 15 values of `X` gave exactly
  the lines of the paths through `X` and nothing for `B`, `C`, `F`, `J`, `M`, `O` and `u8`.
  `T::x` gave nothing while `T` was not defined, and every line once a file defined
  `trait T`, as `docs/cli.md` states for traits.
- **r3-na-3 (linear backtracking).** Correct with nested repetitions. Debug CLI of 47b70e2 and
  of 990c36d (before the fix), `item-diff` from an empty commit:
  - rules `($($($x:ident),*);* !)` and `($($($x:ident),*);*)`, 40 calls of 700 `,`-separated
    names, 40 of 700 `;`-separated names and 40 of 26 groups of 26: 83161 items, same output,
    3.24 s after the fix and 6.75 s before.
  - 40 + 40 calls of 2500 names, over the step budget: same output (no expansion), 1.47 s after
    the fix and 38.03 s before.
  - 100 + 100 calls of 60 groups of 10 names, with a second macro that adds `: $y:ident` per
    group: 126202 items, same output and same `index` digest.
- **r3-na-4 (tree dropper stack).**
  - Threads when `main` calls `set_var` and `remove_var`: the probe threads have been joined,
    and no dependency starts a thread before `main` (`blake3` without `rayon`, no `ctrlc`, no
    static constructors; `ra_ap_syntax` starts only `ParseNodeDropper`). When the variable is
    put back, the dropper thread runs. Its loop only calls `recv`, `try_recv` and `sleep`, and
    std's thread start reads no variable, so nothing reads the environment then. The comment
    now says so.
  - The caller's value is put back exactly. A git wrapper on `PATH` logged `RUST_MIN_STACK` in
    the 4 git children of `index HEAD` for each case: unset (4 unset), empty (4 `set:`),
    `4096` (4 `set:4096`) and the bytes `a\377b=c` (4 `set:a 377 b = c`, from `od -c`).
  - The trick depends on `ra_ap_syntax` starting the dropper lazily with the default stack size.
    The r3-na-4 test depends on timing, so an update could break the trick without a failing
    test. New test `a_deep_macro_expansion_is_freed_without_overflowing_the_stack` (commit
    1bdd54f): the tree of a macro expansion is dropped in `outline` while its `Parse` holds the
    last reference, so it is always freed on the dropper thread. On f11addb (before the r3-na-4
    fix) it failed 5 runs of 5:

    ```text
    thread 'ParseNodeDropper' (60372227) has overflowed its stack
    test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 19 filtered out; finished in 2.70s
    ```

    It passes on 47b70e2 and on this branch, on macOS and Linux.
  - Under an address-space limit, the r3-na-4 fix made things worse: it probes one 1 GB thread
    and then starts two (r4-na-1).

## r4-na-1: every command fails under an address-space limit below about 2.1 GB

**Defect.** `main` ran each command on a thread with a 1 GB stack and exited 1 if that thread
could not start, without a fallback. The r3-na-4 fix first gave the tree dropper thread 1 GB
too, after a probe of one 1 GB thread, so two 1 GB stacks were needed. Under `ulimit -v` (or
strict overcommit), every command then failed below about 2.1 GB, where 40ecf8c~1 needed about
1.1 GB. Linux, `index HEAD` of a one-file repository, debug build
([run 49024053165](https://github.com/figtracer/nanoanalyzer/actions/runs/49024053165) on
47b70e2, [run 49024057587](https://github.com/figtracer/nanoanalyzer/actions/runs/49024057587)
on f11addb, branches `proof/r4-na-1-diag-base` and `proof/r4-na-1-diag-pre`):

| `ulimit -v` (KB) | f11addb (before r3-na-4) | 47b70e2 |
| --- | --- | --- |
| 100000 to 1000000 | exit 1 | exit 1 |
| 1100000 to 2000000 | exit 0 | exit 1 |
| 2200000, 2400000 | exit 0 | exit 0 |

Each failure printed `nanoanalyzer: Resource temporarily unavailable (os error 11)`.

**Test.** `commands_run_under_an_address_space_limit` in `tests/index.rs` (Linux only; macOS
does not enforce `ulimit -v`): `index HEAD` under `ulimit -v` 400000, 1000000 and 1800000 KB
must give the digest of an unlimited run. The repository holds a macro whose expansion is 5000
blocks deep, which the dropper thread always frees, so the run also checks that the dropper's
stack holds what the command thread parses.

```sh
cargo test --locked --test index commands_run_under_an_address_space_limit
```

Test-only commit 1638b4c, branch `proof/r4-na-1-test`
([run 49023653942](https://github.com/figtracer/nanoanalyzer/actions/runs/49023653942)):

```text
thread 'commands_run_under_an_address_space_limit' (2801) panicked at tests/index.rs:1282:5:
test commands_run_under_an_address_space_limit ... FAILED
[
    "ulimit -v 400000: ExitStatus(unix_wait_status(256)): nanoanalyzer: Resource temporarily unavailable (os error 11)",
    "ulimit -v 1000000: ExitStatus(unix_wait_status(256)): nanoanalyzer: Resource temporarily unavailable (os error 11)",
    "ulimit -v 1800000: ExitStatus(unix_wait_status(256)): nanoanalyzer: Resource temporarily unavailable (os error 11)",
]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 20 filtered out; finished in 5.23s
```

**Fix.** Commit 67498ea. `main` takes the first of 1 GB, 256 MB, 64 MB and 16 MB for which two
threads with that stack can run at the same time, gives that size to the dropper thread and to
the command thread, and runs the command on the main thread if no size fits or the command
thread still does not start. The dropper is started only after that probe, so `ra_ap_syntax`
cannot panic on a failed start. `docs/design.md` states the limit. Branch `proof/r4-na-1-fix`
([run 49024073925](https://github.com/figtracer/nanoanalyzer/actions/runs/49024073925)):

```text
test commands_run_under_an_address_space_limit ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 20 filtered out; finished in 21.28s
```

The diagnostic on the fix (`proof/r4-na-1-diag-fix`,
[run 49024078198](https://github.com/figtracer/nanoanalyzer/actions/runs/49024078198)) exits 0
at every limit from 100000 KB to 2400000 KB. Without a limit nothing changes: `vmmap` of the
macOS debug binary during `index HEAD` shows two `Stack` regions of 1.0G (threads 1 and 2) and
the 8160K main stack.

**Limit.** A smaller stack holds less deeply nested code. Under such a limit the macro
matcher's 256 MB thread may not start either; it then runs on the command thread, as before,
where a long call can overflow a 16 or 64 MB stack. Both are stated in `docs/design.md`.

## Not found

- Target 3 found nothing new: 0 defects in r3-na-1, r3-na-2 and r3-na-3 (see above).
- Target 2 found one gap, the timing-dependent r3-na-4 test, now covered by a deterministic test;
  the environment is handled soundly and restored exactly.
- CI on main, checked once each (`gh run list -R figtracer/nanoanalyzer -L 4`): `ci` run
  49023027506 and `bench` run 49023027499, both on 47b70e2, both `success`.

## Checks

At 67498ea plus this file:

- `cargo fmt --all --check`: clean.
- `cargo clippy --all-targets --locked -- -D warnings`: clean, also with
  `--target x86_64-unknown-linux-gnu`.
- `cargo test --locked`: index 20 passed; itemdiff 19 passed, 1 ignored; queries 28 passed;
  source 21 passed; synth_edits 1 passed.
- Linux, `proof/r4-na-linux-suite`
  ([run 49024593018](https://github.com/figtracer/nanoanalyzer/actions/runs/49024593018)):
  fmt, clippy and `cargo test --locked` pass; index 21 passed (with the Linux-only test),
  itemdiff 19 passed and 1 ignored, queries 28, source 21, synth_edits 1.
- `python3 bench/itemdiff/score.py --check`, `bench/queries/score.py --check` and
  `bench/queries/holdout/score.py --check`, with `--reth /Users/gustavo/dev/reth-28564`,
  `--stateless /Users/gustavo/dev/stateless` and the release binary of this branch: exit 0
  each, "check passed"; itemdiff precision 1.0000, recall 1.0000, counters unchanged.
- `python3 bench/itemdiff/test_score.py`: 7 tests OK.
- `SYNTH_SAMPLES=40 cargo test --release --locked --test synth_edits`: 1 passed in 9.65 s.
