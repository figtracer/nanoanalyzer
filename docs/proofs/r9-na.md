# Proofs: r9-na

Round-9 verification of nanoanalyzer: attack the parse process of round 8 (`src/worker.rs`),
its retry rule, `MAX_TREE_DEPTH` and the command thread. Branch `swarm/r9-na`, from
`origin/main` f474d95. All local runs use the target directory and stores of this round only.

Local runs: macOS 26.5.1 (arm64), rustc 1.98.0. Linux runs: GitHub Actions `ubuntu-latest`
(rustc 1.100.1, git 2.56.1), workflow `.github/workflows/proof.yml` with the scripts under
`proof/`, on two branches:

- `proof/r9-na-linux` (ba765e7 plus the workflow), run
  [49055813024](https://github.com/figtracer/nanoanalyzer/actions/runs/49055813024): suite,
  repro of the test-only commit and of the fix, and the matrix 20 times in each of its 7
  columns;
- `proof/r9-na-life` (the same, with only the lifecycle jobs), run
  [49056089162](https://github.com/figtracer/nanoanalyzer/actions/runs/49056089162): parent
  killed, binary deleted or replaced, `/proc` missing, `| head -1`, 20 repeated runs on reth,
  and repeated runs near the `ulimit -v` threshold. (The `life` job of the first run failed
  only in its last `rm`, of a store written as root; its lifecycle lines are the same.)

Words used below: *base* is f474d95, *new* is the tip of this branch.

## Findings

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| r9-na-1 | a parse process whose command is killed keeps running, with its memory, until its current parse ends | `a_parse_process_ends_soon_after_its_command_is_killed` | d53fdbe | ba765e7 |

### r9-na-1: the parse process outlives a killed command

Defect: the child notices the end of its parent only when it reads its next file or writes its
answer. A command killed by pid (`kill`, a supervisor, a CI runner that signals one process)
while the child parses a large file leaves the child running until that parse ends. A 185 MB
file: the parent was killed (SIGTERM) 3 s into the parse and the orphan ran on for 24 s or more at
100% CPU and 6 to 9 GB of RSS (macOS, `ps` every 4 s:
`t+4s: ... 7552176 100.0`, ..., `t+24s: ... 6017872 0.0`). The contract admits files up to 4 GiB,
so this can be minutes. Before round 8 the parse ran in the killed process and ended with it.
Ctrl-C at a terminal is not affected: it signals the whole process group.

Command: `cargo test --locked --test index a_parse_process_ends_soon`.

The test indexes a 12 MB file, waits for the parse process (by `ps`, parent pid and
`__parse-worker`), waits 300 ms, kills the command (SIGKILL), and requires the parse process to be
gone (or a zombie) within 1.5 s.

Test-only commit d53fdbe, on base (macOS):

```
---- a_parse_process_ends_soon_after_its_command_is_killed stdout ----

thread 'a_parse_process_ends_soon_after_its_command_is_killed' (77085154) panicked at tests/index.rs:1662:5:
the parse process ran 4.880772667s after its command was killed
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 31 filtered out; finished in 6.60s
```

Linux, job `repro (d53fdbe)`, three runs: `the parse process ran 7.151314319s`, `7.232608393s`,
`7.14968562s after its command was killed`, `cargo test exit 101` each.

Fix ba765e7: the parent passes its pid to the child (`NANOANALYZER_PARSE_PARENT`), and a thread
of the child (64 KB stack) checks every 100 ms that `getppid()` is still that pid. A child whose
parent ended has another parent, so it then ends at once (`_exit(1)`); nobody reads its output.
The pid comes from the parent rather than from the child's first `getppid()`, so a parent that
dies before the thread starts is noticed too. If the thread cannot start, the child behaves as
before. `docs/design.md` says when the child ends.

Passing at ba765e7, macOS (`cargo test --locked --test index -- parse_process
the_nesting_bound_misses`):

```
test a_parse_process_that_dies_after_an_outline_does_not_fail_the_next_file ... ok
test the_parse_process_writes_the_records_of_parsing_in_process ... ok
test a_shape_that_the_nesting_bound_misses_fails_with_one_line ... ok
test a_parse_process_ends_soon_after_its_command_is_killed ... ok
test a_macro_expansion_that_the_nesting_bound_misses_fails_with_one_line ... ok
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 27 filtered out; finished in 41.30s
```

Linux, job `repro (HEAD)`, three runs: `test result: ok. 1 passed`, `cargo test exit 0` each.
Linux, `proof/life.sh` (a file of 400000 functions, parent killed 1 s in; time until the child
is gone), run 49055813024:

```
base SIGTERM: child 9571 ran 7.38 s after the parent died
base SIGKILL: child 10391 ran 7.43 s after the parent died
new SIGTERM: child 11238 ran 0.04 s after the parent died
new SIGKILL: child 11260 ran 0.03 s after the parent died
```

Run 49056089162 gives base 5.41 s and 5.41 s, new 0.12 s and 0.12 s.

(The SIGINT rows of that script are void: a background job of a non-interactive shell ignores
SIGINT, so the parent ran to the end.) macOS, release build of new, the 185 MB file, SIGTERM 3 s
in: `parent status 143`, and 0.3 s later `worker gone`.

Complete: the child had two ways to notice its parent's end, the end of its input and a failed
write, and both wait for the parse. The watch covers the time in between, on every Unix. The
child's output never mattered after its parent's end. Cost: one sleeping thread per command
that parses; 6 alternating cold `index` runs of reth, base against new: wall 1.61 to 1.74 s
against 1.61 to 1.70 s, user 1.29 to 1.35 s on both (load 1.4 to 1.5); counters and root
unchanged.

## Attacks that found nothing

Each line below was run, and its output is quoted or counted.

### Protocol and lifecycle

- *Framing, partial reads and writes, EINTR:* both sides use `read_exact`, `write_all` and
  `take(len).read_to_end`, which retry `Interrupted` and loop on short counts; the body is read
  without trusting the length for an allocation. A round trip writes the whole file before it
  reads, and the child reads the whole file before it writes, so neither waits on a full pipe
  while the other does; stderr has a reader thread.
- *Very large files:* a 185 MB file of 4M functions new and 78b6e6f (parsing in-process) give the
  same root `1cd417f7…` and stores of the same size (506 MB);
  29.2 s against 28.8 s.
- *Inherited descriptors (macOS, `lsof` during a cold `index`):* the parse process holds its
  three pipes and the fd 3 that the shell gave the command, nothing of `git cat-file`; `git
  cat-file` holds none of the parse process's pipes.
- *Early exit:* `item-diff HEAD~30 HEAD | head -1` on reth prints one line and leaves no parse
  process (macOS; Linux: `pipestatus 0 0`, `parse processes left: 0`). SIGTERM, SIGKILL and
  SIGHUP to a cold `index` of reth at 0.5 s, with base and new: neither child (`git cat-file`
  and the parse process) is left 0.3 s later (macOS).
- *Exec failure:*
  - Linux, binary deleted, and binary replaced by `/bin/true`, between start and first parse
    (a `git` wrapper that sleeps 1 s on `rev-parse`): `exit 0` and the clean root both times,
    since the child runs `/proc/self/exe`.
  - macOS, binary deleted: `nanoanalyzer: cannot start the parse process: No such file or
    directory (os error 2)`, exit 1. Replaced by a copy of `/bin/cat` or `/bin/echo`:
    `nanoanalyzer: bin/reth-bb/build.rs: the parse process was killed by signal 9` (macOS
    kills the unsigned copy), exit 1. See Rejected for a replacement by another build.
  - Linux, `/proc` hidden (tmpfs over `/proc` in a mount namespace): base and new both print
    `nanoanalyzer: cannot start the parse process: no /proc/self/exe available. Is /proc
    mounted?`, exit 1. See Rejected.

### Retry rule and determinism

- *The retry cannot hide a crash or count twice (by reading `Worker::outline`):* only a fresh
  child that dies blames the file; a non-fresh child that dies gets exactly one retry in a
  fresh child, which then blames the file if it dies too; `blobs_parsed` and the store write
  happen once, after an answer.
- *Dropper with a small stack:* driving `__parse-worker` directly with `RUST_MIN_STACK=65536`
  or `16384` and 20 files of 500 or 4000 nested blocks: all 20 answers arrive, then the child
  dies in `ParseNodeDropper` (`has overflowed its stack`), after its answers. In the CLI the retry
  absorbs this: 10 runs each at 64 KB and 16 KB of a repository of 60 such files give identical
  output and `--stats` (`blobs parsed 60`). The case left open by the design (the dropper frees
  a fresh child's only tree before the answer is written) was aimed at with files whose parse
  ends at the dropper's first wake (100 ms): 0 deaths before the answer in 400 fresh children.
- *20 cold runs, macOS:* reth-28564 `index`, `item-diff --format json HEAD~60 HEAD` and
  `HEAD~1 HEAD`, with `--stats`: one distinct output of each in 20 runs; stateless the same
  (its `HEAD~60` does not exist: the same `unknown revision` each run).
- *20 cold runs, Linux:* see `rep20` below.
- *Matrix 20 times, Linux:* in each of the 7 columns, the 59 cells give the same outcome and
  the same message in all 20 runs (`bad 0` in each job); see Checks.
- *Near the `ulimit -v` threshold, Linux:* see `oomrep` below.

### Equivalence with 78b6e6f

`index` (with `--stats`) of the last 60 first-parent commits and `--format json item-diff C~1 C`
of each of them (60 reth, 59 stateless), with 78b6e6f, with f474d95 and with new, each on a
fresh store: `diff -r` of the outputs and of the stores prints nothing (239 outputs, every run
exit 0; 4331 store files for reth). Roots `1c739cca…` (reth) and `c305a51c…` (stateless), as in
rounds 7 and 8.

### `MAX_TREE_DEPTH` and the command thread

- A file 2047 and 2048 directories deep under `ulimit -s 256`: `index`, `item-diff`, `refs`,
  `defs`, `symbols` and `outline` exit 0 with output; 2049: each prints `nanoanalyzer:
  directories nest deeper than 2048 levels`, exit 1.
- Symlinks `src/loop -> .`, `self -> self` and `src/up.rs -> ../sl`: not followed; `index`,
  `refs`, `defs`, `symbols` exit 0; `outline` of a path through a symlink: `no .rs file`.
- 100000 files in one directory (and 100 of them changed in a second commit): cold `index`
  15.6 s (78b6e6f: 14.7 s), `item-diff` 1.6 s (`blobs parsed 100, reused 99900`), `refs` 0.4 s,
  `defs` 0.03 s; same root as 78b6e6f.

## Checks

On new (ba765e7, with this file added) unless said.

- *fmt and clippy:* clean on macOS and in the Linux `suite` job.
- *suite, macOS* (`cargo test --locked`): index 32 passed; itemdiff 19 passed, 1 ignored;
  matrix 1 ignored; queries 28 passed; source 21 passed; synth_edits 1 passed.
- *suite, Linux:* index 35 passed (3 run on Linux only); itemdiff 19 passed, 1 ignored;
  queries 28 passed; source 21 passed; synth_edits 1 passed.
- *matrix, macOS* (`cargo test --release --locked --test matrix -- --ignored`): `test result:
  ok`, 59 rows, 118 cells.
- *matrix, Linux, 20 runs per column* (`proof/matrix20.sh`, run 49055813024): every run of every
  column passes (`cargo test exit 0`, `bad 0` in all 7 jobs), and each column's 59 per-cell
  outcome lines, messages and allocation sizes included, are byte-identical across its 20 runs.
  ok/err per column: none, 1024M, 2048M and `-s` 26/33; 512M 24/35; 256M 23/36; 128M 21/38.
- *scorers* (`--reth /Users/gustavo/dev/reth-28564 --stateless /Users/gustavo/dev/stateless
  --bin <release of ba765e7> --check`):
  - `bench/itemdiff/score.py`: "check passed: every commit matches the baseline: precision
    1.0000 (baseline 1.0000), recall 1.0000 (baseline 1.0000), counters unchanged";
  - `bench/queries/score.py`: "check passed: no score dropped by more than 0.005, counters
    unchanged";
  - `bench/queries/holdout/score.py`: "check passed: no hit rate dropped by more than 0.005".
- `python3 bench/itemdiff/test_score.py`: `Ran 7 tests`, `OK`.
- *rep20, Linux* (paradigmxyz/reth, 20 cold runs of `index` and `--format json item-diff
  HEAD~30 HEAD`, run 49056089162): one distinct pair in 20 runs,
  `20 23de8d0318d4 64d3c9cd32fa 036492ba…`, the JSON 451933 bytes.
- *oomrep, Linux* (`index` of reth under `ulimit -v` 36 to 64 MB by 2 MB, 10 cold runs each):
  run 49056089162:

  ```
  36M: 10 exit 1: nanoanalyzer: cannot start the command thread: Resource temporarily unavailable (os error 11)
  38M: 10 exit 1: nanoanalyzer: cannot start a thread to parse: Resource temporarily unavailable (os error 11)
  40M: 10 exit 1: nanoanalyzer: crates/chainspec/src/spec.rs: out of memory (allocating 152 bytes)
  42M:  2 exit 1: nanoanalyzer: crates/storage/provider/src/providers/database/provider.rs: out of memory (allocating 216 bytes)
        8 exit 1: nanoanalyzer: crates/storage/provider/src/providers/database/provider.rs: out of memory (allocating 72 bytes)
  44M to 64M: 10 exit 0: 036492baa51d0775f2b1cfffc042b706f8e498f5d08139499f70ce73b9c080af (each limit)
  ```

  The script counts 42M as two outcomes and so exits 1; the two differ only in the size of the
  failed allocation (the file, the reason and the exit status are the same), which depends on
  when the child's other threads allocate and free. See Rejected. The thresholds are those of
  round 8 (40 MB fails on `spec.rs`, 44 MB passes), so the watch thread did not move them.

## Rejected

- *Replacing the binary on macOS during a command.* The child runs the path of the current
  executable, so a build that replaced it before the first parse, or before a retry, parses for
  the old parent; if its outlines differ, they are stored under the old `INDEX_VERSION`.
  `docs/design.md` puts this outside the contract. Deleting the binary gives a one-line error
  (above). A handshake in which the child sends its `INDEX_VERSION` would turn the replacement
  into an error; it is noted here, not made, as it changes no contract cell.
- *No `/proc` on Linux.* Every command that parses fails with `cannot start the parse process:
  no /proc/self/exe available. Is /proc mounted?`, on base too; before round 8 (78b6e6f) such a
  command parsed in-process. `docs/design.md` lists this error ("a child that cannot start"),
  and a fallback to parsing in-process would give back the abort that round 8 removed.
- *The size in an out-of-memory message varies near the threshold.* At `ulimit -v` 42 MB,
  `index` of reth always fails on the same file with `out of memory`, but the size of the failed
  allocation was 72 bytes in 8 runs and 216 in 2. The outcome is deterministic; the size is
  diagnostic only.
- *Timing of a dropper overflow in a fresh child.* Documented in `docs/design.md` (Limits); not
  reached in 400 aimed trials with a 16 KB dropper stack, and out of reach with the default
  2 MB stack below `MAX_NESTING`.
