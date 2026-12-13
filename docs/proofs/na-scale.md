# Proofs: na-scale

Scale and speed section. It looks for work that grows faster than the input, repeated work,
unbounded memory and store growth, and measures nanoanalyzer against a similar engine. Branch
`swarm/na-scale`, rebased on `origin/main` 40dd7b9.

Work is measured with counters, which do not depend on the machine: the `--stats` lines and
the I/O counters that `NANOANALYZER_COUNTERS=1` prints (store reads, misses and writes with
their bytes, git objects read, parse processes; see [commands](../cli.md)). Wall time and peak
RSS come only from GitHub Actions runs and are supporting data.

Local runs: macOS 26.5 (arm64). Linux runs: GitHub Actions `ubuntu-latest` (Ubuntu 26.04,
4 vCPUs, 16 GB), workflows on the `proof/na-scale-*` branches.

## Findings

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| na-scale-1 | `item-diff` held one candidate pair for every removed and every added file that share half of the removed file's item names, then sorted them all: quadratic memory. Test programs that hold only `fn main` all share it, so a long range that moves 1000 such files held 1,000,000 pairs | `rename_pairing_holds_candidates_linear_in_the_files` (index) | 177b6c4 | bfc7800 |
| na-scale-2 | `item-diff` derived the full symbol trees of both revisions, so from an empty store a one-file diff parsed every file of the repository (201 blobs for a 200-file repo; 1963 for reth `HEAD~100..HEAD`) | `cold_item_diff_parses_only_the_changed_files` (index) | 76036d8 | 331e3a6 |
| na-scale-3 | a file parsed for a query was looked up in the store twice and its record read back right after it was written: per parsed file 2 misses, 1 write and 1 read, where 1 miss and 1 write do | `a_parsed_outline_is_not_read_back_from_the_store` (index) | 770105c | 1ed4328 |

No stored record changed, so `INDEX_VERSION` stays 27.

## na-scale-1: quadratic rename candidates

`pair_files` built every `(removed, added)` pair whose shared item keys reach 50% of the
removed file's keys, as `(kept, shared, removed, added)` tuples of 32 bytes, and sorted them.
The counter `rename candidates held` (the `item-diff` line of `NANOANALYZER_COUNTERS`) is the
most pairs held at once.

```
cargo test --locked --test index rename_pairing_holds_candidates_linear_in_the_files
```

At 177b6c4 (test only):

```
held 1000000 candidate pairs for 1000 renamed files
test result: FAILED. 0 passed; 1 failed
```

At bfc7800 it passes. The fix keys every file's item names by index into one sorted list,
keeps for each removed file a list of at most 64 best candidates among the unpaired added
files, and a heap of each list's head. A head whose added file has paired moves to the next
entry; an exhausted list that was cut is computed again. The next valid head is always the
greedy's next pair, so the pairing is the same: `rename_pairing_equals_the_greedy_over_all_candidates`
(itemdiff) compares it with the old sort-everything pairing on 3000 seeded random cases with
few keys and up to 150 files a side, where lists are cut and computed again.

Limit: the time to count shared keys is still the sum of the posting lists of a file's keys,
so 1000 files that all hold `fn main` count 1000 x 1000 shared keys. Memory is at most 64
candidates per removed file.

## na-scale-2: a cold item-diff parsed both whole revisions

```
cargo test --locked --test index cold_item_diff_parses_only_the_changed_files
```

At 76036d8 (test only), a 200-file repository with one edited file:

```
assertion `left == right` failed: diff: nodes read 6, outlines read 2
derive: blobs parsed 201, reused 19; nodes built 15, reused 9
  left: "201"
 right: "2"
```

At 331e3a6 it passes: blobs parsed 2. `item-diff` no longer derives symbol trees. It walks the
two git trees, skips every subtree and file with the same git id on both sides, and reads the
outlines of the `.rs` files that differ. Git ids are content hashes, so the skip is exact. The
output does not change: the item-diff scorer stays at precision, recall, op and change-type
accuracy 1.0000 on its 35 commits. Its cost counters moved (baseline updated in 331e3a6):
`blobs_reused`, `nodes_built` and `nodes_reused` are 0, since nothing is derived, and
`nodes_read` now counts git trees, which also differ for changes to other files (1232 in all).
A file whose blob changed but whose outline did not, as after a comment edit, is now read
and compared; it still gives no change. `defs` after an `item-diff` in the same store now
derives its revision itself, from the outlines that `item-diff` stored.

## na-scale-3: a parsed outline was read back

```
cargo test --locked --test index a_parsed_outline_is_not_read_back_from_the_store
```

At 770105c (test only), a one-file `item-diff` from an empty store:

```
store reads 2 (148 bytes), misses 4, writes 2 (148 bytes)
test result: FAILED. 0 passed; 1 failed
```

At 1ed4328 it passes: `store reads 0 (0 bytes), misses 2, writes 2`. `Index::outline` looked
the record up, then `derive_blob` looked it up again, parsed, wrote it, and `outline` read it
back. Now one function parses, stores and returns the record and its outline.

## Parsing in several processes

Not a defect: a cold derivation parsed one file at a time, so cold commands used one CPU, and
`item-diff` over long ranges was slower than the compared engine (bevy `v0.14.0..v0.15.0` cold 2.72 s against
1.74 s, run 49093697393). 26d6dfb and b54d564 parse the files of a derivation, and the files
that differ for `item-diff`, in one process per CPU (at most 8), over slices split up front and
joined before use. reth `v1.0.0..HEAD` cold went from 3.57 s to 1.79 s; every cold row in
`docs/results.md` is now faster than the compared engine. Tests:

- `parsing_in_several_processes_gives_the_records_of_a_serial_parse` (index): the store is byte
  for byte that of a serial derivation, with the same counters.
- `checking_for_a_record_does_not_read_it` (index): indexing a commit after its parent reads
  37 records (9 nodes, 9 name records, 19 outlines). The first version listed the files to
  parse by reading every stored outline: 74 reads, 45146 bytes. Fixed in d7e0cdb before it
  reached main.

Two more faults of the first version, fixed in the same series: a thread that cannot start
under an address-space limit panicked (9c51a3c, caught by
`commands_on_the_main_thread_fail_cleanly_under_an_address_space_limit` on Linux), and parse
processes started from several threads at once could hang a command on macOS (00775dd starts
them from one thread). 00775dd also re-checks the store before each batch of 256 files, so that
commands started together share parsing. They still repeat some: 32 agents at once on an
empty store took 27.2 s, against 20.4 s before parsing in several processes and 4.3 s one after
another (runs 49092691874 and 49103965448).

## Linux proof

Run 49103540172 (branch `proof/na-scale-repro`): fmt, clippy and `cargo test --locked` pass;
each test-only commit fails its test (output above, the same on Linux) and the tip passes all
of them. Speed and agent runs: 49091024967 (scale), 49092691874 (before), 49103965448 (tip).

## Rejected

- A stored `diff/<from tree>/<to tree>` record, asked for by na-swarm. A warm `item-diff` takes
  0.014 to 0.36 s on reth and polkadot-sdk, and most of it is process start and reading two
  outlines per changed file; a record would save at most that, cost one more record format
  (an `INDEX_VERSION` bump), and grow the store per pair of revisions. Left out.

- Store growth per commit. Indexing 2000 first-parent commits of reth one after another
  writes 2.47 GB: outlines 163 MB (8260 records), symbol tree nodes 462 MB (18537) and name
  records 1.84 GB (18537), about 1.2 MB a commit while the outlines grow 80 KB a commit
  (Actions run 49091024967). Each directory on a changed path gets a new node and a new name
  record, and both hold summaries of the whole subtree: the Bloom filters of each entry and
  the sorted name hashes. So a commit writes data in proportion to the names under the
  changed directories, not to the change. Deduplicating records by content saves 28% of the
  name bytes only (11385 of 18537 records distinct). It is the cost of the filters that
  `defs` and `refs` use to skip subtrees, documented in design.md ("make a from-scratch
  store 43% larger"); bounding it needs a new layout of the summaries (content-defined chunks
  of the name lists, or filters stored apart from the nodes). Sent to the coordinator as a
  design question, not fixed here.
- A whole-tree derivation stops at the first file over the nesting limit. On rust-lang/rust
  1.83.0, `index`, `defs`, `refs` and `symbols` fail on
  `tests/ui/issues/issue-74564-if-expr-stack-overflow.rs:7` (nesting 36447): by design and
  documented in design.md and cli.md. Since na-scale-2, `item-diff` reads only the files that
  differ, so it fails only when such a file changed. Sent to the coordinator.
