# Proofs: integrate-na

Defects that appear only when the section branches are merged. Branch: `swarm/integrate-na`,
from `origin/main` 4ca5269, with merges of `swarm/verify-na-source` (a3d58e9),
`swarm/verify-na-queries` (b57dfd8) and `swarm/verify-na-itemdiff` (c766685). All runs below
use a target directory of this branch only. To reproduce a finding, check out its test-only
commit and run its test, then do the same at the fix commit:

```sh
git checkout <commit>
cargo test --locked --test <file> <test> -- --exact
```

## integrate-na-1: damaged name records in a partial clone are fetched one by one

**Defect.** na-source prefetches, in one fetch, the blobs that deriving a revision will parse
(`Index::needed_blobs`). It stops at every tree whose node is in the store. na-queries added a
names record beside each node. When a parent node is built, a stored subdirectory node gives
its names from that record, and if the record is missing or damaged, `Index::tree_names`
rebuilds them from the outlines of the subdirectory's files. If those outlines are damaged too,
their blobs are parsed again. The prefetch plan did not include them, so git fetched each one
on its own from inside `cat-file`: the slow path and the gc race of na-source-1, the same class
as verify-na-source-3. Neither branch alone has it: na-source has no names records, and
na-queries has no prefetch.

**Test.** `damaged_name_records_in_a_partial_clone_are_prefetched` in `tests/source.rs`: a
full clone fills the store for `HEAD~2`, every names and outline record is emptied (the nodes
stay), then `index HEAD~1` runs in the blobless clone. `HEAD~1` changes only `lib.rs`, so its
root node is new and `sub/` is reused from the store.

Test-only commit 3282a13 (on the merge b57dfd8):

```text
test damaged_name_records_in_a_partial_clone_are_prefetched ... FAILED
assertion `left == right` failed: one fetch for lib.rs and the five blobs of sub/
  left: 6
 right: 1
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 17 filtered out; finished in 1.04s
```

**Fix** 2ee9f7d: `needed_blobs` takes `want_names`, as `derive_tree` does. A stored tree is
skipped only if it is the root or its names record is in the store too (`Store::contains`, so
a damaged record counts as missing); otherwise its `.rs` blobs without an outline are added.
Passes:

```text
test damaged_name_records_in_a_partial_clone_are_prefetched ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 17 filtered out; finished in 0.90s
```

**Complete because** `needed_blobs` now follows the same cases as `derive_tree` and
`tree_names`: a missing node is built from its tree, and a stored node that is not the root is
read with its names, rebuilt from its entries when the record is missing. It lists the blobs of
a superset of those entries (all `.rs` blobs of the tree, not only those that the node keeps),
which can only fetch more, never fewer. The check runs only in a partial clone.

## integrate-na-2: function bodies expand macros and define them for the module

**Defect.** na-queries walks the bodies of functions, consts and statics and runs the item
builder there with `local` set, so items inside bodies go to `Outline::defs`. na-itemdiff added
three steps to that builder that assume module level: it expands calls of the file's own
`macro_rules!`, it records every `macro_rules!` in the module's macro table, and it lists an
unnamed `const _` as an item named `_`. Merged as the union of both sides, the body walk ran
all three:

- a call inside a function body added generated items, so `item-diff` reported
  `+ struct f::Local` beside `~ fn f [body]`, although items inside bodies are not listed;
- a `macro_rules!` defined inside a body was used to expand later calls in the module, where
  rustc does not see it;
- a `const _` inside a body became a `defs` entry named `_`.

**Test.** `function_bodies_do_not_expand_macros_or_define_them_for_the_module` in
`tests/itemdiff.rs`. Test-only commit 18cf9ab (on the merge c766685); the first assertion
fails:

```text
test function_bodies_do_not_expand_macros_or_define_them_for_the_module ... FAILED
assertion `left == right` failed
  left: ["f::Local"]
 right: []
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 17 filtered out; finished in 0.00s
```

With each assertion turned into a soft check on that commit, all four differ:

```text
MISMATCH left: ["f::Local"] right: []
MISMATCH left: ["+f::Local", "~f s=false b=true a=false"] right: ["~f s=false b=true a=false"]
MISMATCH left: ["Leak"] right: []
MISMATCH left: ["f::_", "f::_::In"] right: ["f::_::In"]
```

**Fix** d94a0bb: in `local` mode the builder does not expand macro calls (item and associated
item), does not add a `macro_rules!` to the macro table, and does not list `const _`. The
`macro_rules!` itself is still a `defs` entry, and the body of a `const _` is still scanned
under `_`, as on na-queries. Passes:

```text
test function_bodies_do_not_expand_macros_or_define_them_for_the_module ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 17 filtered out; finished in 0.00s
```

**Complete because** `local` is set only by the body walk, and every module-level step of
na-itemdiff's builder (`expand_call` from both call sites, the macro table, `constant`) now
checks it. Outside bodies the builder is unchanged, so `Outline.items` and `Outline.generated`
are what na-itemdiff builds; the item-diff scorer gives the same per-commit results before and
after the fix. Known limit, as on na-itemdiff: items that a macro call inside a body would
define are not in `defs`.

## Rejected

None.
