# Proofs: r2-na

Round-2 verification of nanoanalyzer after round 1 was merged. Branch: `swarm/r2-na`, from
`origin/main` 376ac1d. All runs use target directories of this branch only and private
stores. To reproduce a finding, check out its test-only commit and run its test, then do the
same at the fix commit:

```sh
git checkout <commit>
cargo test --locked --test <file> <test>
```

## Round-1 fixes re-checked

Each test-only commit was checked out in a separate worktree and its test run, then the same
at the fix commit. Every test-only commit touches only tests (9e066a6 touches
`bench/itemdiff/test_score.py` and the bench workflow).

| Finding | Test-only | Fails with | Fix | Passes |
| --- | --- | --- | --- | --- |
| verify-na-source-1 | edf616c | commit-graph fatal in the fetch | 7e8cc8d | yes |
| verify-na-source-2 | 2084c38 | `left: 5 right: 1` fetches | 1087f6b | yes |
| verify-na-source-3 | 9871c26 | 5 fetches, want 1 | b51c6a2 | yes |
| verify-na-source-4 | a03ff82 | `# 0 files` instead of the `n\x5cxff.rs` diff | bd8a4e9 | yes |
| verify-na-source-5 | 564eb86 | `?? .nanoanalyzer/` in the worktree | cc36ada | yes |
| verify-na-source-6 | 8198405 | unknown revision `HEAD~1` | 19f26e3 | yes |
| verify-na-source-7 | ede4351 | no .rs file `old.rs` | c26c04f | yes |
| verify-na-queries-1 | fbc40f6 | 2 failed | 0d6e202 | 4 passed |
| verify-na-queries-2 | 9d55f2c | `A::new, inner::new, outer::new` instead of `A::new` | fdb7094 | yes |
| verify-na-itemdiff-1 | 9e066a6 | `test_score.py`: 5 failures | 15f7e6d | 7 OK |
| verify-na-itemdiff-2 | 2542964 | fails | af0a834 | yes |
| verify-na-itemdiff-3 | b5f693e | fails | a617c70 | yes |
| verify-na-itemdiff-4 | 8a566ed | `["Other","Other"]` instead of `["A","B"]` | 379c72a | yes |
| verify-na-itemdiff-5 | a81f242 | `["Foo::invented"]` | 356c71d | yes |
| verify-na-itemdiff-6 | 3d4cd38 | JSON version 1, want 2 | 71fa957 | yes |
| integrate-na-1 | 3282a13 | 6 fetches, want 1 | 2ee9f7d | yes |
| integrate-na-2 | 18cf9ab | `["f::Local"]` | d94a0bb | yes |

All of these tests still pass on this branch.

## Combinations

- Bloom name summaries and macro-generated items. `defs`, `symbols` and the names records read
  `Outline.items` and `Outline.defs` only, never `Outline.generated`. So `defs` never lists a
  generated item, and Bloom pruning cannot drop one it would list. Repro: a file with
  `macro_rules! mk { ($n:ident) => { pub struct $n; impl $n { pub fn hello() {} } }; }` and
  `mk!(Gen);` gives no hit for `defs HEAD Gen`, `hello` or `Gen::hello`; `refs HEAD Gen::hello`
  finds the call site. This matches the documented scope (no macros); see Rejected.
- Partial clone prefetch and item-diff moves across files. A move of `fn x` from `a1.rs` to
  `b.rs` in a blobless clone gives the same output as a full clone. A store that holds the
  nodes but whose outline records are damaged fetched each blob on its own: r2-na-1.
- Store record check and the names space. Emptying every names record of a stored revision
  and then indexing a later revision gives the same `defs` and `refs` output as a fresh store:
  300 names each on stateless (`HEAD~5` to `HEAD`, 42 records damaged) and on reth (`HEAD~20`
  to `HEAD`, 606 records damaged), 600 queries each, 0 differ.
- JSON version 2. A script checked every documented key, type, op, status and the totals
  against `docs/cli.md`: 324 item-diff objects (the cold and warm runs of the equivalence
  check below), and 35 `index`, `defs` (with and without `--from`) and `refs` runs on
  stateless and reth. 0 errors. The item-diff objects cover all four file statuses, all four
  item ops, `kept` numbers and generated items.

## Synthetic edits

Commit 231d0d8 adds 16 edit kinds to `tests/synth_edits.rs`: attribute order, `#[cfg_attr]`,
doc comment to `#[doc]`, visibility restriction (`pub(crate)`, `pub(super)`), field
visibility, lifetime rename, impl block split, use split, use merge, inner attribute, fn
qualifier, body literal, body statement swap, one-element tuple and tail semicolon. Each has
its expected report.

`SYNTH_SAMPLES=40 cargo test --release --locked --test synth_edits`: 1 passed in 8.82 s.
5251 cases, 1334 of them the new kinds, 74 skipped because the edit gave a syntax error, 0
failures. Cases per new kind: attribute order 5, cfg_attr 110, doc attribute form 156,
visibility restriction 64, field visibility 20, lifetime rename 3, impl split 8, use split
15, use merge 14, inner attribute 183, fn qualifier 133, body literal 183, body swap 223,
one-element tuple 16, tail semicolon 201. No real change went silent.

## Cold and warm store

`item-diff <c>~1 <c>` for the first-parent commits of each repository, once with an empty
store and once with one store reused across all commits, using a release build of 376ac1d.
Text output and JSON without `stats` compared.

- stateless `origin/main`: 63 first-parent commits; 62 compared (the root has no parent),
  0 differ.
- reth `HEAD`: 100 commits compared, 0 differ.

## r2-na-1: damaged outlines under stored nodes are fetched one by one

**Defect.** A damaged store record reads as missing (verify-na-source-3). The prefetch of a
partial clone plans its blobs from the nodes it must build, and stops at stored nodes. A
stored node whose outline records are damaged still has to parse those blobs when a query
reads the outlines. `item-diff`, `defs`, `refs` and `symbols` read outlines under stored
nodes without a prefetch, so git fetched each blob on its own from inside `cat-file`. With
a `gc` running beside the fetch, that broke the command.

**Test.** `damaged_outlines_under_stored_nodes_are_prefetched_for_item_diff` and
`..._for_queries` in `tests/source.rs`: a full clone fills the store, all outline records are
emptied, then the commands run in the blobless clone with a fetch wrapper that runs `gc`.

Test-only commit c01d923:

```text
damaged_outlines_under_stored_nodes_are_prefetched_for_queries --- FAILED
damaged_outlines_under_stored_nodes_are_prefetched_for_item_diff --- FAILED
nanoanalyzer: git cat-file exited while reading object ed8a676669c562884cab675e24b31cf4952eabe5
nanoanalyzer: git cat-file exited while reading object ed8de0112acf47620a69f098a57af16c39b77236
test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 18 filtered out; finished in 1.15s
```

**Fix.** Commit 0e0be86. `ObjectSource::prefetch` takes several roots. `Index` keeps the
roots it derived and gains `prefetch_outlines`, which fetches the blobs of the given files
whose outlines are not in the store, in one fetch. `item-diff` walks both trees first, then
prefetches every outline it will read; `defs`, `refs` and `symbols` prefetch their candidate
files. `docs/design.md` states it.

```text
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 18 filtered out; finished in 2.10s
```

**Limit.** A damaged subdirectory node is derived again on its own, with its own fetch, so
a cold `item-diff` of two such revisions takes one fetch per side. The output is the same.

## r2-na-2: a turbofish at the start of a file panics a qualified `refs`

**Defect.** `ident_uses` reads the path segment before `::name` with `name(m - 3)`. A file
that starts with `::<T>::target` has its match at token 2, so `m - 3` underflowed and the
command panicked (debug) or read a wrong index (release).

**Test.** `refs_of_a_qualified_name_survive_a_turbofish_at_the_start_of_a_file` in
`tests/queries.rs`.

Test-only commit 04827ad:

```text
refs_of_a_qualified_name_survive_a_turbofish_at_the_start_of_a_file --- FAILED
thread 'refs_of_a_qualified_name_survive_a_turbofish_at_the_start_of_a_file' panicked at src/outline.rs:472:36:
attempt to subtract with overflow
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 26 filtered out; finished in 0.08s
```

**Fix.** Commit 479bb2e: `m.checked_sub(3)`, no segment when there is none.

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 26 filtered out; finished in 0.08s
```

**Completeness.** The other index arithmetic in `src/outline.rs`, `src/expand.rs` and the
codecs was read for the same shape. Codec counts are bounded by the bytes left in the record,
so a damaged length cannot allocate more than the record size.

## r2-na-3: a long call of a local macro overflows the stack

**Defect.** The `macro_rules!` matcher recurses at each step of a repetition. A call with
about 5000 token trees, well within the 20000-step budget, overflowed the 8 MB main stack.
The abort killed the command, and every command derives the whole tree, so no command worked
on such a repository.

**Test.** `a_long_call_of_a_local_macro_does_not_overflow_the_stack` in `tests/itemdiff.rs`:
`macro_rules! items { ($($t:tt)*) => { $($t)* }; }` called with 1500 `fn a<i>() {}`.

Test-only commit 0e80899:

```text
a_long_call_of_a_local_macro_does_not_overflow_the_stack --- FAILED
fatal runtime error: stack overflow, aborting
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 18 filtered out; finished in 0.66s
```

**Fix.** Commit 948e5f2. The matcher runs on a scoped thread with a 256 MB stack, of which
only touched pages are used. Two copies then made the call quadratic: each repetition step
copied the list of finished iterations, and each transcribed iteration copied every binding.
Iterations are now a shared linked list, and a transcribed iteration copies only the bindings
it does not repeat. A release run on a call of 1660 functions (6640 token trees) took 1.89 s
of user time with the thread alone and 0.02 s after both changes.

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 18 filtered out; finished in 0.53s
```

**Completeness.** A debug build at the budget edge (1660 functions) and past it (3000
functions, budget exhausted, no expansion) exits 0. The itemdiff scorer is unchanged.

## r2-na-4: deeply nested code overflows the stack

**Defect.** The `ra_ap_parser` parser recurses with the nesting of the code. A file with
10000 nested parentheses overflowed the 8 MB main thread (`Parser::nth` in the backtrace) and
aborted every command on the repository. 100000 chained `else if` did the same in a release
build.

**Test.** `deeply_nested_code_does_not_overflow_the_stack` in `tests/index.rs`: `outline` of
a file with 10000 nested parentheses.

Test-only commit b6c5a75:

```text
deeply_nested_code_does_not_overflow_the_stack --- FAILED
fatal runtime error: stack overflow, aborting
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 17 filtered out; finished in 0.30s
```

**Fix.** Commit 42bbe90: `main` runs the command on a thread with a 1 GB stack.

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 17 filtered out; finished in 4.02s
```

**Limit.** In a release build, 100000 nested parentheses and 100000 chained `else if` now
exit 0. The parentheses take about 20 s, because rowan's node cache hashes each node again
at each level (0.32 s user for 10000 levels, 1.23 s for 20000). 1000000 levels was stopped
unfinished after about 2.5 minutes. `docs/design.md` states the limit.

## Rejected

- `defs` does not find items made by a local `macro_rules!` call. By design: `docs/design.md`
  and `README.md` exclude macros from `defs`, and `item-diff` reports them with
  `(from a macro call)`.
- A doc comment rewritten as `#[doc = "..."]` with the same text is reported as an attrs
  change. It is a real source change and is visible, not silent.
- A lifetime rename and an impl block split are reported as changes. Both are real changes
  and visible.
- In a partial clone, a cold `item-diff` of two revisions takes one fetch per derived side,
  and one per damaged subdirectory node. The output is correct; only the fetch count differs.
- Token-tree hashing does not tell `a > (x,)` from `a > (x)`, a comma inside a `$e:expr`
  fragment such as `x as HashMap<K, V>`, and `Vec<u8>=` glued into `>=` inside a `$t:ty`
  fragment. These are the documented token-tree limits and are rare.
