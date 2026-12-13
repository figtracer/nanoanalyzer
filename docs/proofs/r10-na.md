# Proofs: r10-na

Round-10 verification of nanoanalyzer: attack the watchdog of r9-na-1, demonstrate the
rejected, limit and argued items of earlier rounds, check `item-diff` end to end against an
independent oracle, and run the final checks. Branch `swarm/r10-na`, from `origin/main`
3813fe3. All local runs use the target directory and stores of this round only.

Local runs: macOS 26.5.1 (arm64), rustc 1.98.0. Linux runs: GitHub Actions, workflow
`.github/workflows/proof.yml` with the scripts under `proof/`, on two branches:

- `proof/r10-na-linux` (an earlier tip of this branch, 4f88d9d, plus the workflow), run
  [49058337889](https://github.com/figtracer/nanoanalyzer/actions/runs/49058337889): the
  watchdog attacks on `ubuntu-latest` (x86_64) and `ubuntu-24.04-arm` (aarch64), the matrix
  and the out-of-memory checks of round 7. The watchdog code is the same at the final tip.
- `proof/r10-na-final` (the final tip plus the workflow), run
  [49060672394](https://github.com/figtracer/nanoanalyzer/actions/runs/49060672394): suite, the
  three test-only commits failing and the tip passing, the matrix in its 7 columns, the
  watchdog jobs again and the out-of-memory checks.

Words used below: *base* is 3813fe3, *tip* is the tip of this branch.

## Findings

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| r10-na-1 | `item-diff` does not report a visibility or attribute change of a `use` | `visibility_and_attribute_changes_of_a_use_are_changes` | fa484ef | ec98574 |
| r10-na-2 | in an `expr` or `pat` fragment, the commas inside generic arguments after `as` or in a qualified path end the fragment, so a call expands by the wrong rule | `generic_arguments_of_a_cast_or_a_qualified_path_do_not_end_an_expr_or_a_pat` | c1d8e1b | 095475f |
| r10-na-3 | parsing as edition 2024 drops items that edition 2021 code names `gen` | `items_named_gen_in_edition_2021_code_are_compared` | 9e54233 | ef1d6dc |

Each fix changes stored records, so `INDEX_VERSION` goes from 6 to 7 (r10-na-1, outline
`FORMAT` 4 to 5), 8 (r10-na-2) and 9 (r10-na-3, now `9-ra_ap_syntax-0.0.370-e2021`). Old
stores stay in their own `v<version>` directories and are never read.

### r10-na-1: use visibility and attributes are not compared

Defect: a `use` edge held its container, path, alias, glob flag and line, and `item-diff`
compared only those. `use a::B` to `pub use a::B`, `pub(crate)`, or an added or removed
`#[cfg(..)]`, `#[allow(..)]` or doc comment on a `use` gave `# 0 files`. Such a change alters
the public API or what is compiled, so a reviewer who trusts `item-diff` misses it.

Real instances in the target repos, both silent on base:

- stateless d61ab92698 adds `#[cfg(feature = "reth-trie")]` to `pub use
  validation::stateless_validation`, to its `_recovered` sibling and to
  `tries::default::StatelessSparseTrie`;
- stateless e3c7051d67 adds `#[allow(clippy::disallowed_types)]` to `use
  alloy_primitives::map::B256Map`.

Command: `cargo test --locked --test itemdiff visibility_and_attribute_changes_of_a_use`.

Test-only commit fa484ef, on base code:

```
thread 'visibility_and_attribute_changes_of_a_use_are_changes' panicked at tests/itemdiff.rs:605:5:
assertion `left == right` failed
  left: "src/lib.rs (modified)\n  + use a::I\n# 1 files: 0 added, 0 removed, 0 changed items\n"
 right: "src/lib.rs (modified)\n  + use a::I\n  ~ use a::B [signature]  `use a::B` -> `pub use a::B`  :2\n  ~ use a::C [attrs]  :3\n  ...
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 20 filtered out
```

Fix ec98574: a use edge also holds the visibility text and the attribute hash of its `use`
item. `item-diff` pairs old and new edges by (container, path, alias, glob), first those with
equal visibility and attributes, then the rest, and reports a pair that differs as
`~ use path [signature, attrs]`, with both visibilities when they differ. JSON gains `vis`
on `+` and `-` use objects and a `~` object with `old_vis` and `changed`. The command passes
at fix and at tip (`test result: ok`), and the Linux repro jobs show the same.

Complete: every field of a `UseEdge` is now part of the comparison; reordering inside a use
tree still gives `# 0 files` (checked in the same test). The JSON output stays version 2: the
new op and field only add to it, as earlier rounds did with `moved`.

### r10-na-2: generic arguments in fragments read as comparisons

Defect: in a `$e:expr` fragment the expander opened a generic list only at a turbofish, and in
`$p:pat` only at a turbofish or a leading qualified path. In `m!(x as HashMap<K, V>)`,
`m!(a + <HashMap<K, V>>::new())` or `m!(A | <T as Tr<A, B>>::C)` the `<` was taken as a
comparison, the fragment ended at the comma, and the call matched a later rule. rustc parses
a type after `as` and a qualified path where an operand or subpattern starts, so it takes the
rule with one fragment. `item-diff` then listed an item that rustc never defines and missed
the one it does.

Each expected rule was checked with `rustc --edition 2021 --crate-type lib --emit=metadata`
(a file that names `One`, then `Two`, compiles only for the rule rustc chose).

Command: `cargo test --locked --test itemdiff generic_arguments_of_a_cast`.

Test-only commit c1d8e1b, on the code of ec98574:

```
thread 'generic_arguments_of_a_cast_or_a_qualified_path_do_not_end_an_expr_or_a_pat' panicked at tests/itemdiff.rs:577:9:
assertion `left == right` failed: m!(x as HashMap<K, V>);
  left: ["Two"]
 right: ["One"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 21 filtered out
```

Fix 095475f: after `as`, the expander follows the type: a `<` there opens generic arguments
until a token that cannot continue a type, or a `<` or `<<` right after closed arguments,
`(..)` or `[..]`, which is a comparison or shift. In an `expr` a `<` opens a qualified path
where an operand starts (after an operator or a keyword that takes an expression), and in a
`pat` where a subpattern starts (after `|`, `@`, `&`, `..=`, `mut`, `ref`, `box`). The test
passes at tip, with 10 `One` and 7 `Two` expressions and 5 `One` and 2 `Two` patterns.

Differential fuzz against rustc 1.98 (`exprfuzz.py`, random expressions from casts, qualified
paths, comparisons, shifts, turbofish and closures, 300 calls per seed, each call checked with
rustc as above, invalid ones skipped):

| code | seeds | wrong rule |
| --- | --- | --- |
| ec98574 (before the fix) | 6 to 10 | 24, 24, 24, 24, 22 (118) |
| the fix, before its `pat` part (the `expr` code is the same as 095475f) | 1 to 10 (3000 calls) | 0 |

Every call that the tip does not expand holds a `|` in an `expr`, which the expander refuses
by design. Indexing 122348 registry `.rs` files (all of `~/.cargo/registry/src`, one commit)
gives the same root with the code of r10-na-1 and of this fix, 095475f
(`f65ae1925f56d15f6a152538a03ea86125d8734fdf3df1600294e33917e3dc80`, separate stores), so no real call
changes rule; reth and stateless HEAD roots are also unchanged.

Limit, documented in `docs/design.md`: a `>=` or `>>=` glued to the end of a `ty` fragment, as
in `m!(Vec<u8>= x)`, is not split as rustc splits it, so such a call can still take another
rule. rustfmt writes `Vec<u8> = x`.

### r10-na-3: items named gen are lost

Defect: every file was parsed as edition 2024, where `gen` is a keyword. Edition 2021 code
uses `gen` as a name, and the parser then drops the item and what it holds: syn 2.0.87's
`mod gen { pub mod fold; .. }`, rand 0.8's `Rng::gen`, any `fn gen`. Outlines lack them, and
`item-diff` reports no change to them. Found in demonstration D19: replacing `pub fn gen() {}`
with a macro call gave only `+ toplevel mk!`, with no `- fn gen`.

Command: `cargo test --locked --test itemdiff items_named_gen`.

Test-only commit 9e54233, on the code of 095475f:

```
thread 'items_named_gen_in_edition_2021_code_are_compared' panicked at tests/itemdiff.rs:707:5:
assertion `left == right` failed
  left: ["Rng"]
 right: ["gen", "gen::fold", "Rng", "Rng::gen", "gen"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 22 filtered out
```

Fix ef1d6dc: parse as edition 2021. In `ra_ap_parser` 0.0.370 the editions 2021 and 2024
differ only in two places: `gen` is a keyword from 2024 on (used only for `gen` blocks and
`gen fn`, which are not stable), and 2024 reserves the `#"` prefix (an error in 2024 code
anyway). Stable 2024 syntax (`unsafe extern`, `use<..>`, `safe fn`, async closures) is not
gated by edition in the parser. The nesting scan and the warm-up parse of the parse process use
the same constant. The test passes at tip, and D19 now gives `- fn gen  pub fn gen()`.

Effect on real code: of the 398 registry files that use `gen` in an item or call position,
79 change outline, with 195 more items; one file (cookie-factory 0.3.3) loses one bogus item,
an `impl` split out of a `fn` signature that has a parameter named `gen`. The reth and
stateless HEAD roots do not change: neither uses `gen` as a name.

## Target 1: the watchdog of r9-na-1

Here *base* is f474d95, before r9-na-1, and *min-stack* is the tip built with
`stack_size(1)` for the watch thread (the system minimum). The child's watch thread reads `NANOANALYZER_PARSE_PARENT`, falls back to `parent_id()`,
polls `getppid()` every 100 ms and calls `_exit(1)` when it changes. Its stack is 64 KB.

| attack | result | verdict |
| --- | --- | --- |
| subreaper (`prctl(PR_SET_CHILD_SUBREAPER)` in a parent, command killed) | orphan reparented to the subreaper, not 1. Ran on after the kill: base 5.00 s (x86_64), 7.20 s (arm); tip 0.08 s, 0.10 s; min-stack 0.09 s, 0.10 s. Full runs under the subreaper give correct roots | safe |
| command as pid 1 of a PID namespace (`unshare -pf --mount-proc`) | exit 0, correct roots for base, tip and min-stack | safe |
| shell as namespace pid 1, command pid 2 killed | child ran on: base 4.63 s, tip 0.12 s, min-stack 0.12 s | safe |
| `unshare -p` without fork | base and tip both fail with `cannot start the command thread: Invalid argument (os error 22)`: the kernel refuses `CLONE_THREAD` after `unshare(CLONE_NEWPID)` | not watchdog related, rejected below |
| the variable leaking into commands that the process runs | strace: only `/proc/self/exe __parse-worker` has it. `git rev-parse`, `cat-file --batch` and `config --get-regexp` do not. The parse process made 27 `clone3` calls, all `CLONE_THREAD` | safe |
| user-set `NANOANALYZER_PARSE_PARENT` (unset, 1, 0, garbage, 99999999, empty) | same root on stateless (macOS) and on the Linux fixture; the parent sets the variable for its child, which overrides the user's value | safe |
| a worker started by hand with a dead pid in the variable | exits 1 at once (0.00 s); with a live pid it runs and exits 0 when stdin closes | safe: only a hand-started worker reads a wrong value |
| 64 KB stack | thread stack minimum is 16384 (x86_64) and 131072 (aarch64, glibc rounds up); TLS memsz 168 bytes. A build with `stack_size(1)` passes the r9 test 3 of 3 on macOS, x86_64 and aarch64 and gives the subreaper results above | safe |

## Target 2: earlier rejected, limit and argued items

Only items where being wrong could give wrong output, a silent miss in `item-diff`, a
corrupted store, a crash or a hang are demonstrated. D numbers are cases of
`demos.sh` (macOS, tip binary of each stage).

| item | source | claim | verdict |
| --- | --- | --- | --- |
| shallow clone, revision outside the history | na-source | one-line error | demonstrated safe (D1: `unknown revision HEAD~1`, exit 1) |
| tag and branch both `v2` | na-source | resolves to the tag, as git does | demonstrated safe (D2) |
| revision that starts with `-` | na-source | not passed as an option to git | demonstrated safe (D3: `--output=..` is an unknown revision, no file written) |
| SHA-256 repositories | na-source | work | demonstrated safe (D4) |
| newline, tab, quote, backslash in file names | na-source | read and escaped correctly | demonstrated safe (D5: JSON parses, paths exact). A non-UTF-8 name cannot be made on APFS; covered by the `\xNN` tests of verify-na-source-4 |
| binary or non-UTF-8 `.rs` file | na-source | parsed lossily without error | demonstrated; a change from byte `\xff` to `\xfe` in a string is not reported (D6). Rejected below: such a file is not Rust |
| six concurrent `index` runs on one store | na-source | one root, no partial records | demonstrated safe (D7: one root, 0 tmp files, a rerun reuses everything, same root as a fresh store) |
| store of an older `INDEX_VERSION` | na-source | never read | demonstrated safe (D8: a `v6` directory with garbage is ignored) |
| zero-padded modes, `\xNN` collision, damaged records | na-source, verify-na-source | skipped, escaped, detected | covered by existing tests, pass at tip |
| submodules and symlinks not followed | na-source, design Limits | skipped by design | demonstrated (D20: `outline` of a symlink says `no .rs file`); a documented limit |
| loose impl pairing | na-itemdiff | pairs `impl Foo<A>` with `impl Foo<B>` only when left over, shows both | demonstrated safe (D13) |
| moves | verify-na-itemdiff | a move with a new body stays `-`/`+`; two identical candidates stay `-` and two `+` | demonstrated safe (D15) |
| doc comment to `#[doc]` | r2-na | reported as attrs | demonstrated (D16) |
| `a > (x,)` against `a > (x)`, trailing comma in macro arguments | r2-na, design Limits | not told apart | demonstrated as documented (D17, and the ignored test fails as documented at tip) |
| rename, `const _` | design Limits, na-queries | rename is `-` and `+`; `const _` change visible | demonstrated (D18) |
| "may now be macro-generated" hint | design Limits | set only for local macros | D19 found r10-na-3 instead; at tip the hint appears on `- fn gen` |
| macro expansion of `expr` fragments | design Limits | follow-set rules with generic lists of turbofish | finding r10-na-2 |
| use edges | design | container, path, alias, glob | finding r10-na-1 |
| parse as one edition | design | outline depends on blob bytes only | finding r10-na-3 |
| nesting, stacks, `MAX_TREE_DEPTH`, out of memory | r3 to r9, design Limits | bounded, clean error | covered by the matrix (7 columns, Linux) and the `oom` job, which pass at tip |
| watchdog | r9-na | ends the child within 100 ms | target 1 above |
| ranking of `defs` and `refs`, store size, cold fetch count | na-queries, verify-na-queries, r2-na | ranking choices and sizes | not pursued: ranking and performance |
| replacing the binary on macOS, no `/proc` | r9-na | clean error | not pursued: shown in r9-na on Linux, no change since |

## Target 3: item-diff against an independent oracle

Oracle (`oracle2.py`, no shared code): a hand-written Rust lexer that splits top-level items,
and the items inside `impl`, `trait`, `mod` and `extern` blocks, by bracket depth, keys each
item by container, kind and name, and compares the token text of each key between the two
sides. It also lists `use` paths with their visibility and attributes. A change that
nanoanalyzer reports is mapped by line to the deepest oracle item that holds it.

Commits: 30 random first-parent commits of reth (`/Users/gustavo/dev/reth-28564`) and 30 of
stateless, seed 10. Tip binary, fresh store:

| repo | commits | item keys agree | use edges agree | oracle only | nanoanalyzer only | unmapped |
| --- | --- | --- | --- | --- | --- | --- |
| stateless | 30 | 443 | 89 | 0 | 0 | 0 |
| reth | 30 | 431 | 102 | 0 | 0 | 0 |

Before r10-na-1 the same run gave 4 use edges that only the oracle reported: the two
stateless commits above. They are the finding, not an oracle error.

Mutation check of the oracle comparison: dropping the first item or use change of each commit
from nanoanalyzer's output is flagged in every commit that has one (items: stateless 17 of 17,
reth 25 of 25; uses: 13 of 13 in both).

## Target 4: final run

At tip ef1d6dc, macOS:

- `cargo fmt --all --check`: clean.
- `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`: clean.
- `cargo test --locked`: 9 test binaries, 104 passed, 0 failed, 2 ignored.
- `cargo test --locked --release --test matrix -- --ignored`: `input_contract_matrix ... ok`.
- `cargo test --locked --release --test itemdiff -- --ignored`: the documented
  trailing-comma limit fails as documented (`left: []`).
- `bench/itemdiff/score.py --check`: 35 commits, precision 1.0000, recall 1.0000,
  `check passed`.
- `bench/queries/score.py --check`: `check passed: no score dropped by more than 0.005,
  counters unchanged`.
- `bench/queries/holdout/score.py --check`: `check passed`.
- `python3 bench/itemdiff/test_score.py`: 7 tests, OK.

Linux, run 49060672394 (`proof/r10-na-final`, the tip plus the workflow): every job passed.

- suite: fmt and clippy clean, `cargo test --locked` 107 passed, 0 failed, 2 ignored.
- repro: at fa484ef, c1d8e1b and 9e54233 each test fails (`cargo test exit 101`, with
  `left: "src/lib.rs (modified)\n  + use a::I\n# 1 ...`, `left: ["Two"]` and
  `left: ["Rng"]`); at the tip each passes (`cargo test exit 0`).
- matrix: all 7 columns (none, 128M, 256M, 512M, 1024M, 2048M, `-s`) pass.
- watch, x86_64 and aarch64: the r9 test passes 3 of 3 for the tip and for min-stack; the
  table of target 1 holds at the tip (for example subreaper: base 7.29 s, tip 0.11 s,
  min-stack 0.09 s; namespace shell as pid 1: base 7.32 s, tip 0.1 s, min-stack 0.1 s).
- oom: passes.

## Rejected

- *A `.rs` file that is not UTF-8.* It is read lossily, so a change between two invalid bytes
  is not reported (D6). rustc rejects such a file, so no buildable code is affected.
- *`unshare -p` without fork.* The command fails at once with a clear error, the same on base.
  The kernel refuses thread creation after `unshare(CLONE_NEWPID)` in the calling process;
  `unshare -pf` works.
- *A user-set `NANOANALYZER_PARSE_PARENT`.* Only the hand-started worker reads a value the
  user set; the parent always sets its own.
- *`>=` glued after a `ty` fragment.* Kept as a documented limit (r10-na-2): rustfmt never
  writes it, and splitting glued tokens changes every fragment kind.
