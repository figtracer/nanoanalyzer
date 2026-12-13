# Proofs: r7-na

Round-7 verification of nanoanalyzer: the soundness of the nesting bound, the OOM hook and
the malloc arena setting, a regression check on real code, and a final run. Branch
`swarm/r7-na`, from `origin/main` feea11d. All local runs use the target directories of this
round only and private stores.

Local runs: macOS 26.5.1 (arm64), rustc 1.98.0, load average 1.5 to 3.5. Linux runs: GitHub
Actions `ubuntu-latest`, branch `proof/r7-na-matrix` (the commits of this branch plus
`.github/workflows/proof.yml`, `proof/oom.sh` and `proof/arena.sh`), runs
[49048890821](https://github.com/figtracer/nanoanalyzer/actions/runs/49048890821) and
[49049178271](https://github.com/figtracer/nanoanalyzer/actions/runs/49049178271).

Words used below: *base* is feea11d (round 6), *old* is 1ce581e (round 5), *new* is the tip
of this branch.

## Method

The bound is sound if, for every input under `MAX_NESTING`, parsing fits the 32 MB parse
stack and freeing the tree fits the 2 MB stack of the `ra_ap_syntax` dropper thread. Two
measures check that per input, with tools built against the branch (not committed):

- *stack per unit*: the parse thread's stack is painted before parsing, and the bytes used
  are divided by the bound. 32 MB / 4096 is 8 KB, so any input over 8 KB per unit can crash
  under the limit. `docs/design.md` gives up to 1.2 KB for the shapes of round 6.
- *depth per unit*: the depth of the tree divided by the bound. Freeing takes 80 bytes a
  level, so the 2 MB dropper stack holds 6 levels per unit at the limit; `docs/design.md`
  claims 3.

The inputs were the shapes of round 6, hand-made shapes from reading the error recovery of
`ra_ap_parser` 0.0.370 (where it takes a token into an error node and goes on, or leaves a
construct early), and random files. Each random file is a unit of 1 to 6 tokens (seeds
`fzs1` to `fzs4`) or 1 to 8 tokens (seeds 11 to 46), drawn from a vocabulary of 80 tokens or
116 tokens and token sequences. The unit is repeated 400 times (`fzs`) or 200 times with its
closing brackets, in one of 13 contexts. Every
hole was then checked with a real crash: a file at 100k to 1M units, committed in a
two-commit repository, and `nanoanalyzer item-diff HEAD~1 HEAD` in a release build.

## Findings

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| r7-na-1 | tokens of token trees and `#` skipped by the bound, but parsed as code | `tokens_that_the_parser_reads_as_code_count_toward_the_limit` | 11f17e3 | 956aed9 |
| r7-na-2 | runs ended at `;`, `,`, `=>`, `|` or `}` where the parser goes on | `runs_end_only_where_the_parser_has_ended_every_construct` | 3246ec4 | 57022b2 |
| r7-na-3 | the scan was quadratic in open `<` groups: over 60 s on 2.5 MB | `the_nesting_scan_takes_linear_time` | 630a721 | a7e4d72 |
| r7-na-4 | more early run ends, found by fuzzing the r7-na-2 fix | `runs_found_by_fuzzing_end_only_where_the_parser_has_ended_every_construct` | 7e91928 | 8a67cc1 |

5832fed adds the shapes to `tests/matrix.rs`; 891fc57 updates `docs/design.md`. Each test
runs `index HEAD` on a repository with the file `src/x.rs` and requires the one-line refusal
(`nanoanalyzer: src/x.rs:1: code nests too deeply to parse (nesting N, limit 4096)`, exit 1,
empty stdout).

### r7-na-1: tokens that the parser reads as code were not counted

Defect: the bound counted only the groups inside a macro call's token tree, since the parser
does not read those tokens, and nothing of `#` and `#!`. But the parser reads a token tree as
code where it takes no macro call: after a field name (`x.y !(..)`), in a field list
(`struct S { y !{..} }`), for `macro_rules! y (..)` in an expression, and for `do yeet !(..)`.
And `#` or `#!` that start no attribute nest. Impact: a 200 KB file aborts every command on
the repository (SIGABRT, stack overflow of the parse thread), as in round 6.

Repro on base:

```
printf 'fn f() { x.y !(%sx) }\n' "$(python3 -c 'print("!"*200000, end="")')" > src/x.rs
nanoanalyzer -C <repo> item-diff HEAD~1 HEAD
thread '<unknown>' has overflowed its stack
fatal runtime error: stack overflow, aborting
```

Test-only commit 11f17e3, on base:

```
field: ExitStatus(unix_wait_status(6)):
thread '<unknown>' (72540888) has overflowed its stack
fatal runtime error: stack overflow, aborting
field list: ExitStatus(unix_wait_status(6)):
...
macro_rules in an expression: ExitStatus(unix_wait_status(6)):
...
yeet: ExitStatus(unix_wait_status(6)):
...
#!: ExitStatus(unix_wait_status(6)):
...
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 21 filtered out; finished in 0.66s
```

Fix 956aed9: the tokens of token trees and attributes count as any others, and `#` and `!`
always count. To keep long macro calls under the limit, a name, literal or lifetime right
after another one is not counted, since two of them in a row never nest. Passing:

```
test tokens_that_the_parser_reads_as_code_count_toward_the_limit ... ok
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 17 filtered out; finished in 1.21s
```

(with `deeply_nested_code_does_not_overflow_the_stack`,
`code_nested_over_the_limit_fails_with_one_line` and the two dropper tests). Complete: no token is skipped any more. The macro rows of the
matrix (1M tokens, 1M arguments, local macro calls) stay *ok*.

### r7-na-2: runs ended where the parser goes on

Defect: a run, the chain of tokens counted toward a group's bound, ended at `;`, `,`, `=>`,
a match-arm `|` and a `}` before a token that cannot continue an expression. The parser goes
on past all of them in some places:

- after an operator or keyword it takes a `;`, `,` or `=>` into an error node and goes on
  (`! ; % ! ; % ...`, `f(=> => ...)`);
- after `x = a < b >` a `;` is the right side of the `>`;
- it leaves a match arm's pattern at the first token that is no pattern (`|| yield`), and
  then reads the arm's `|` as operators;
- a `}` in closure parameters, in a `let` or `for` pattern, or in generic arguments does not
  end them;
- the bars after `for<'a>` or `async move` open closures.

Impact: SIGABRT on files of 0.2 to 6 MB. Some shapes overflow when parsing; the left chains
(`! ; %`, `f(=> =>`) overflow when the parse thread frees a tree 1M levels deep.

Test-only commit 3246ec4, on 956aed9:

```
`;` after `!`: ExitStatus(unix_wait_status(6)):
thread '<unknown>' (72600402) has overflowed its stack
fatal runtime error: stack overflow, aborting
`=>` in arguments: ExitStatus(unix_wait_status(6)):
...
`;` after a comparison: ExitStatus(unix_wait_status(6)):
...
`|` after the pattern: ExitStatus(unix_wait_status(6)):
...
`}` in a `let` pattern: ExitStatus(unix_wait_status(6)):
...
`}` in closure parameters: ExitStatus(unix_wait_status(6)):
...
closure binders: ExitStatus(unix_wait_status(6)):
...
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 22 filtered out; finished in 6.85s
```

Fix 57022b2:

- `;`, `,` and `=>` end a run only after the end of an operand. After the `>` of generic
  arguments, a `;` or `,` ends the run unless an operator follows.
- A match arm's pattern is followed by a small state machine; its `|` ends a run only while
  the alternative before it is a whole pattern.
- A `}` does not end a run in closure parameters, in a `let` or `for` pattern, or in generic
  arguments.
- `for<'a>` no longer makes the next bar an operator. Between closure bars, a bar after
  anything but the end of a pattern or type opens a nested closure.

The rules are written at the top of `src/nesting.rs`. Passing:

```
test runs_end_only_where_the_parser_has_ended_every_construct ... ok
test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 17 filtered out; finished in 2.87s
```

Limit: the rules follow the error recovery of `ra_ap_parser` 0.0.370. r7-na-4 shows that
fuzzing still found holes after this commit. See the fuzz counts below for what was checked
after r7-na-4.

### r7-na-3: quadratic scan under many open `<` groups

Defect: at each closing bracket, the scan looked down its stack for a bracket group, past
every `<` group still open. With many `<` open outside any bracket, the scan took time
quadratic in them before the file was refused. Impact: base took 4 s on
`type T = a<…(b)…;` at 100k units and 34 s at 300k units (1.5 MB). The matrix row
`open `<` groups 1M` (2.5 MB) gave `no exit within 60 s` on base, with no limit and with
`-s 256K`.

Test-only commit 630a721 (300k units, 30 s deadline), on 57022b2:

```
thread 'the_nesting_scan_takes_linear_time' (72616116) panicked at tests/index.rs:1308:13:
no exit within 30s
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 23 filtered out; finished in 30.07s
```

Fix a7e4d72: the scan keeps a count of the bracket groups on its stack. Passing:

```
test the_nesting_scan_takes_linear_time ... ok
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 21 filtered out; finished in 2.81s
```

Complete: the rest of the scan does constant work per token, except the lookahead for the
next significant token, which skips only trivia.

### r7-na-4: early run ends found by fuzzing the r7-na-2 fix

Defect: 102000 random files run against 57022b2+a7e4d72 found 5 with a bound of 13 to 17
whose parse used 89 to 183 KB of stack (6 to 14 KB per unit; the limit allows 8 KB). Four
causes:

- a `..=` in a `let` or `for` pattern ended the pattern, as a `=` does (the lexer gives
  `.`, `.`, `=`);
- the `]` of an attribute counted as the end of an operand before `=>`, which the parser
  splits into `=` and `>`;
- the parser reads the bar after a struct literal (`S {} |`) as an operator, but the scan
  took it to open closure parameters, so the parity of all later bars was wrong;
- the scan read a contextual keyword such as `yeet` as a keyword, but the parser reads it as
  a name, so the bar after it is an operator.

Impact: SIGABRT on 200k units, on base and on a7e4d72.

Test-only commit 7e91928, on 5832fed:

```
`..=` in a `let` pattern: ExitStatus(unix_wait_status(6)):
thread '<unknown>' (73276197) has overflowed its stack
fatal runtime error: stack overflow, aborting
`=>` after an attribute: ExitStatus(unix_wait_status(6)):
...
`|` after a struct literal: ExitStatus(unix_wait_status(6)):
...
`|` after `yeet`: ExitStatus(unix_wait_status(6)):
...
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 24 filtered out; finished in 2.44s
```

Fix 8a67cc1:

- only a `=` of its own ends a `let` or `for` pattern;
- the `]` of an attribute ends no operand;
- after a `|` that follows a `}`, only a `;` ends the run;
- contextual keywords stay names.

Passing:

```
test runs_found_by_fuzzing_end_only_where_the_parser_has_ended_every_construct ... ok
test runs_end_only_where_the_parser_has_ended_every_construct ... ok
test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 16 filtered out; finished in 2.89s
```

Limit: this is evidence, not a proof. The bound is read from tokens, and the parser's error
recovery has more paths than were tried. Checks on 8a67cc1:

- *Hand-made shapes:* all 17 crash shapes of this round at 200k to 1M units are refused with
  the one-line error, each in 1 s or less.
- *Stack:* the 5 fuzz holes now take 45 to 151 bytes per unit. Fresh random files (18000
  files, seeds 41 to 46) take at most 1155 bytes per unit, about 7 times below the 8 KB at
  which the 32 MB stack could overflow. A further 12596 files of the earlier seeds also ran;
  none was over 1500 bytes per unit at a bound over 3.
- *Depth:* the largest depth per unit is 2.97 (9000 files), under the 3 that
  `docs/design.md` gives and half of what the 2 MB dropper stack holds.

## Real code

- *Bounds:* `bnd` over the 123798 `.rs` files of the cargo registry, reth-28564 and
  stateless, on 8a67cc1:
  - the largest bound is 815 (`time-0.3.55/tests/integration/util.rs` and `date.rs`), then
    772 (`funty-2.0.0/src/lib.rs`), against 770 on base;
  - 0 files are over 4096, and 11 are over 500;
  - reth's largest bound is 128 and stateless's is 74.

  The bounds before the fix of r7-na-4 were the same (max 815, 11 over 500).
- *item-diff and index:* the regression check ran on old, base and new. Each binary ran
  `index HEAD` and `--format json item-diff C~1 C` for the last 60 first-parent commits of
  reth-28564 and stateless (60 diffs on reth, 59 on stateless whose 60th commit is the
  root), each binary with a fresh private store. Every output file is byte-identical across
  the three binaries, stats included (`diff -r -q` prints nothing), and every run exits 0.
  The index roots are `1c739cca…` (reth) and `c305a51c…` (stateless).
- *Macro expansions over the limit:* an instrumented copy of base, and one of new, parsed all
  123798 files. Each logged every local macro expansion that `expand_call` tried:

  | Binary | parsed | did not parse | refused by the limit | largest bound of an expansion |
  | --- | --- | --- | --- | --- |
  | base | 46013 | 1407 | 0 | 165 |
  | new | 46013 | 1407 | 0 | 165 |

  The 46013 expansions that parse are 45806 in the registry, 143 in reth and 64 in
  stateless. No real generated item is dropped by the limit. No file was refused.

## Final run

On new 891fc57, macOS:

- `cargo fmt --all --check`: clean.
- `cargo clippy --all-targets --locked -- -D warnings`: clean.
- `cargo test --locked`:
  - index 25 passed;
  - itemdiff 19 passed, 1 ignored;
  - queries 28 passed;
  - source 21 passed;
  - synth_edits 1 passed;
  - matrix 1 ignored.
- `cargo test --release --locked --test matrix -- --ignored`: passes. All 57 rows are `ok`
  or `err` as the contract wants. With `MATRIX_BIN` set to base, the new rows give signal 6
  (token tree after a field, `#!`, `;` after `!`, closure binders, all at 1M) and
  `no exit within 60 s` (open `<` groups 1M).
- `bench/itemdiff/score.py --check`: "check passed: every commit matches the baseline:
  precision 1.0000 (baseline 1.0000), recall 1.0000 (baseline 1.0000), counters unchanged".
- `bench/queries/score.py --check`: "check passed: no score dropped by more than 0.005,
  counters unchanged".
- `bench/queries/holdout/score.py --check`: "check passed: no hit rate dropped by more than
  0.005".
- `python3 bench/itemdiff/test_score.py`: 7 tests OK.

### Linux, run [49048890821](https://github.com/figtracer/nanoanalyzer/actions/runs/49048890821)

rustc 1.100.1, git 2.56.1, glibc 2.43. Proof branch commit 2b260c1 (891fc57 plus the
workflow).

- *suite:* fmt and clippy clean. `cargo test --locked`:
  - index 28 passed (3 tests run on Linux only);
  - itemdiff 19 passed, 1 ignored;
  - queries 28 passed;
  - source 21 passed;
  - synth_edits 1 passed.
- *matrix:* all 7 jobs of new pass. Every job of base fails. The new rows (each cell is
  base/new; *ABRT* is SIGABRT, *HANG* no exit within 60 s):

| Input | none | v 128M | v 256M | v 512M | v 1024M | v 2048M | s 256K |
| --- | --- | --- | --- | --- | --- | --- | --- |
| token tree after a field 1k | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok |
| token tree after a field 1M | ABRT/err | ABRT/err | ABRT/err | ABRT/err | ABRT/err | ABRT/err | ABRT/err |
| `#!` 1k | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok |
| `#!` 1M | ABRT/err | ABRT/err | ABRT/err | ABRT/err | ABRT/err | ABRT/err | ABRT/err |
| `;` after `!` 1k | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok |
| `;` after `!` 1M | ABRT/err | err/err | err/err | ABRT/err | ABRT/err | ABRT/err | ABRT/err |
| closure binders 1k | ok/err | ok/err | ok/err | ok/err | ok/err | ok/err | ok/err |
| closure binders 1M | ABRT/err | err/err | err/err | ABRT/err | ABRT/err | ABRT/err | ABRT/err |
| open `<` groups 1k | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok | ok/ok |
| open `<` groups 1M | HANG/err | HANG/err | HANG/err | HANG/err | HANG/err | HANG/err | HANG/err |

  Base gives *err* under 128 and 256 MB for two rows because it runs out of memory there
  first. *closure binders 1k* is *ok* on base and *err* on new, which the contract allows:
  its bound is over the limit, like the round-6 row *closures 1k*. Every other row is the
  same as in round 6.
- *arena:* 8 alternating cold `index HEAD` runs of paradigmxyz/reth bf41f74 (4 CPUs, load
  1.67 at start). The binaries are feea11d and feea11d with the `mallopt` call removed.
  Means:

  | Binary | wall s | user s | sys s | max RSS KB | voluntary switches |
  | --- | --- | --- | --- | --- | --- |
  | `M_ARENA_MAX=1` | 2.328 | 2.149 | 0.441 | 17461 | 12002 |
  | default arenas | 2.316 | 2.136 | 0.441 | 17984 | 11776 |

  Every run gives the root `036492ba…`. Walls range over 2.30 to 2.36 and 2.29 to 2.35, so
  the 0.5% difference is inside the noise.

### Linux OOM check, run [49049178271](https://github.com/figtracer/nanoanalyzer/actions/runs/49049178271)

`proof/oom.sh` on new (proof branch commit f6efe4b, the same code as 2b260c1; an earlier
version of the job ran in run 49048890821 at 64 MB to 1 GB, where every run succeeded).
Repository: paradigmxyz/reth bf41f74, cloned with depth 2. The script runs `index HEAD` and
`--format json item-diff HEAD~1 HEAD` under `ulimit -v` from 8 to 68 MB in 2 MB steps, each
with an empty store. Each run must succeed (JSON that parses), or exit 1 with empty stdout
and one stderr line. Then the store left by each run is used again without a limit: `index`
must print the clean root `036492ba…` and item-diff the clean JSON (stats aside). Result:
`runs 62, bad 0`.

| Limit | Result of both commands |
| --- | --- |
| 8 MB | exit 1: git cannot load libc |
| 10 to 28 MB | exit 1: ``unknown revision `HEAD` `` (``HEAD~1`` for item-diff) |
| 30 to 38 MB | exit 1: `cannot start a thread to parse` |
| 40 to 50 MB | exit 1: `out of memory (allocating N bytes)`, N from 104 B to 1.4 MB |
| 52 to 68 MB | correct output |

Every store left under a limit gave the clean output again, and none held a `.tmp-` file.
`unknown revision` under 30 MB is a misleading message: git itself could not run there. It
is still one error line and exit 1, and it is below the contract's 128 MB, so it is noted
here and not filed.

## Rejected

- *`_exit(1)` and stdout.* The OOM hook exits without flushing. Rust's stdout is a
  `LineWriter`: it writes out everything up to the last newline of each write, so only an
  unfinished line can stay in its buffer.
  - Every JSON output is one `writeln!` whose arguments are built before it starts. Writing
    the pieces of a `format_args!` to a `LineWriter` allocates nothing, so an allocation
    failure happens before the first byte or not at all. A JSON consumer sees a whole object
    or empty stdout with exit 1.
  - The text outputs write a line at a time. In the one place where a line takes several
    writes (`outline`), they allocate nothing in between. So a text consumer sees whole
    lines and exit 1, as for any error in the middle of a listing.
  - The `oom` job (above) checks both under 31 address-space limits, 11 of which run out of
    memory or threads.
- *Store under OOM.* `Store::put` writes a `.tmp-PID-SEQ` file and renames it, and every
  record ends in a BLAKE3 check that reads as missing when damaged. An exit at any point
  leaves complete records and stray temporary files. The `oom` job (above) uses each store left by a
  run under a limit again, without the limit: `index` must give the clean digest and
  `item-diff` the clean JSON.
- *`M_ARENA_MAX=1`.* The threads that allocate are the command thread (waiting while the
  parse thread runs), the parse thread and the `ra_ap_syntax` dropper thread, which frees
  trees while the next file parses. One arena makes those frees take the lock that the parse
  thread's allocations take. The `arena` job (above) times cold `index` of reth with and
  without the setting: no difference beyond noise, and 3% less peak memory with one arena.
