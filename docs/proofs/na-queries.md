# Proofs: na-queries

Section scope: the `defs` and `refs` queries (`src/query.rs`, `src/outline.rs`,
`src/symtree.rs`), measured by `bench/queries/score.py`.

## na-queries-1: `defs` misses fields, variants and items inside bodies

Defect: `defs` only searched outline items. Named fields, enum variants and items inside
function bodies (such as a `macro_rules!` inside a method) were never found. On reth, 9 of 36
sample identifiers had no hit at all (hit@any 0.75); on stateless, 4 of 44 (0.91).

Reproduce:

```sh
cargo test --locked --test queries defs_
```

Test-only commit `56ff673` (`test: reproduce defs missing fields, variants and items inside
bodies`) on base `4ca5269`. Output there:

```text
test defs_finds_enum_variants_and_their_fields ... FAILED
test defs_ranks_fields_after_methods_for_a_path ... FAILED
test defs_finds_named_fields ... FAILED
test defs_finds_items_inside_bodies ... FAILED
test defs_finds_associated_consts_and_types ... ok
thread 'defs_finds_enum_variants_and_their_fields' panicked at tests/queries.rs:137:5:
  left: []
 right: ["src/lib.rs:3 variant Fork::Prague"]
thread 'defs_finds_named_fields' panicked at tests/queries.rs:105:5:
  left: []
 right: ["src/lib.rs:4 field Config::port"]
thread 'defs_finds_items_inside_bodies' panicked at tests/queries.rs:166:5:
  left: []
 right: ["src/lib.rs:5 macro_rules Msg::decode::variant"]
test result: FAILED. 2 passed; 4 failed
```

Fix: the fix commit after `56ff673` (see the branch log). The outline gets a `defs` list
(outline format 3, `INDEX_VERSION` 3) with named fields, variants (and their fields), and
items inside `fn`, `const` and `static` bodies, including closures and `const _` blocks. They
are not outline items, so `outline` and `item-diff` do not change. Within a rank, a field
sorts after the others for a qualified name (a path cannot name a field), and an item inside a
body sorts last. The same command then passes: `test result: ok. 6 passed`.

Scorer, before (base) and after:

| Measure | reth before | reth after | stateless before | stateless after |
| --- | --- | --- | --- | --- |
| defs plain hit@1 | 0.4722 | 0.6389 | 0.5682 | 0.6136 |
| defs plain hit@any | 0.7500 | 1.0000 | 0.9091 | 1.0000 |
| defs from hit@1 | 0.5833 | 0.7778 | 0.6591 | 0.7273 |
| defs from hit@any | 0.7500 | 1.0000 | 0.9091 | 1.0000 |
| defs qualified hit@1 | 0.9167 | 0.9167 | 0.9333 | 0.9333 |
| refs precision / recall | 0.0321 / 1.0 | 0.0321 / 1.0 | 0.4845 / 1.0 | 0.4845 / 1.0 |

Derivation counters are unchanged. `bench/itemdiff/score.py --check` passes with the same
precision, recall and counters (`nodes_read 1176, outlines_read 1073`).

Complete for: named fields of structs, unions and struct-like variants; variants; items in
bodies, including nested functions and impls. Known limits: tuple fields have no name; items
made by macros and items inside a macro call's token tree are not found. Associated consts and
types were already outline items (`defs_finds_associated_consts_and_types` passes on base), so
they are not part of this finding.

## na-queries-2: `defs` and `refs` read every outline of the tree

Defect: `defs` and `refs` walked every symbol tree node and decoded every outline, whatever
the name. On reth, every query read 509 nodes and 1414 outlines, about 75 ms even for a name
that is nowhere.

Reproduce:

```sh
cargo test --locked --test queries reads_only
```

Test-only commit `5d4c1b4` (`test: reproduce defs and refs reading every outline of the
tree`), on top of the counter commit `eac4583`, which adds `nodes_read`, `outlines_read` and
`blobs_read` to the JSON stats of `defs` and `refs`. Output there:

```text
test defs_reads_only_subtrees_that_define_the_name ... FAILED
test refs_reads_only_subtrees_that_mention_the_ident ... FAILED
thread 'defs_reads_only_subtrees_that_define_the_name' panicked at tests/queries.rs:299:5:
  left: (12, 15)
 right: (4, 1)
thread 'refs_reads_only_subtrees_that_mention_the_ident' panicked at tests/queries.rs:325:5:
  left: (12, 15, 2)
 right: (6, 2, 2)
test result: FAILED. 0 passed; 2 failed
```

Fix: the commit after `5d4c1b4`. Each symbol tree entry carries two Bloom filters (about 12
bits per name, 5 probes): the names `defs` can find under it, and its identifiers. `defs` and
`refs` descend only into entries whose filter has the name. A name record per node (sorted
64-bit name hashes, store space `names`) lets derivation build a parent's filters without
reading the whole subtree. Node format 2, `INDEX_VERSION` 4. The same command then passes.

Counters, summed over every query the query scorer runs (`defs`, `defs --from`, `defs
Type::name`, `refs` per identifier), before (`eac4583`) and after:

| Repo | Query | nodes read | outlines read | blobs read |
| --- | --- | --- | --- | --- |
| reth (120 queries) | defs | 18324 -> 1575 | 50904 -> 1561 | 0 -> 0 |
| | defs --from | 18728 -> 1979 | 50940 -> 1597 | 0 -> 0 |
| | defs Type::name | 6108 -> 1051 | 16968 -> 1255 | 0 -> 0 |
| | refs | 18324 -> 2861 | 50904 -> 4038 | 4015 -> 4015 |
| stateless (147 queries) | defs | 1584 -> 274 | 2156 -> 106 | 0 -> 0 |
| | defs --from | 1984 -> 674 | 2200 -> 150 | 0 -> 0 |
| | defs Type::name | 540 -> 106 | 735 -> 57 | 0 -> 0 |
| | refs | 1584 -> 409 | 2156 -> 288 | 286 -> 286 |

Per query on reth: `defs stream_with_incoming_pings` 509 nodes and 1414 outlines -> 7 and 2;
`defs new` 509/1414 -> 341/500; `refs new` 509/1414 -> 463/910.

The answers do not change: `bench/queries/score.py --check` passes on both repositories with
the same scores and derivation counters, and `bench/itemdiff/score.py --check` passes with the
same scores and counters.

Wall time on reth, warm store, median of 7 runs alternating before and after, load 2.45 at
the start and 2.65 at the end (`uptime`, 1-minute average; 18 logical CPUs):

| Query | before | after |
| --- | --- | --- |
| defs stream_with_incoming_pings | 79.4 ms | 14.4 ms |
| defs new | 78.9 ms | 41.3 ms |
| defs NoSharedCapabilities --from ... | 74.5 ms | 12.2 ms |
| refs NoSharedCapabilities | 74.9 ms | 15.6 ms |
| refs new | 223.0 ms | 202.9 ms |
| refs Nowhere_at_all | 73.0 ms | 10.3 ms |

Cost: a from-scratch reth store grows from 17.9 MB to 24.4 MB (`du -sk`), of which the
name records are 6.0 MB. Deriving reth from scratch took 1.42 s before and 1.49 s after
(median of 3, alternating). The item-diff scorer took 45.2 s before and 50.4 s after (one run
each, load 2.5), because a rebuilt directory node reads the outlines of its unchanged files
and the name records of its unchanged subdirectories. The derivation counters do not change.

Limit: a name that is in most subtrees, such as `new`, still reads most outlines. `symbols`
matches substrings and cannot use the filters. Wall times are from a laptop at load 2.5; the
counters are the primary measure.
