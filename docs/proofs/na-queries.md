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
