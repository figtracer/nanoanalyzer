# Proofs: na-queries

Section scope: the `defs` and `refs` queries (`src/query.rs`, `src/outline.rs`,
`src/symtree.rs`), measured by `bench/queries/score.py`.

All test runs and scorer numbers below were re-made with this section's own target dirs
(`target-na-queries`, and `target-na-queries-check` for a separate worktree that checks out
each commit), after the shared `target-nanoanalyzer` was found unsafe. They match the numbers
first recorded. Failure output is trimmed to the summary, panic and assertion lines.

## na-queries-1: `defs` misses fields, variants and items inside bodies

Defect: `defs` searched outline items only. Named fields, enum variants and items inside function bodies (such as a `macro_rules!` inside a method) were never found. On reth, 9 of 36 sample identifiers had no hit at all (hit@any 0.75); on stateless, 4 of 44 (0.91).

Reproduce:

```sh
cargo test --locked --test queries -- defs_finds defs_ranks_fields
```

Test-only commit `56ff673`. Output there:

```text
test defs_finds_enum_variants_and_their_fields ... FAILED
test defs_ranks_fields_after_methods_for_a_path ... FAILED
test defs_finds_named_fields ... FAILED
test defs_finds_items_inside_bodies ... FAILED
thread 'defs_finds_enum_variants_and_their_fields' panicked at tests/queries.rs:152:5:
  left: []
 right: ["src/lib.rs:3 variant Fork::Prague"]
thread 'defs_ranks_fields_after_methods_for_a_path' panicked at tests/queries.rs:129:5:
  left: ["src/lib.rs:6 fn Trie::hash"]
 right: ["src/lib.rs:6 fn Trie::hash", "src/lib.rs:2 field Trie::hash"]
thread 'defs_finds_named_fields' panicked at tests/queries.rs:105:5:
  left: []
 right: ["src/lib.rs:4 field Config::port"]
thread 'defs_finds_items_inside_bodies' panicked at tests/queries.rs:184:5:
  left: []
 right: ["src/lib.rs:5 macro_rules Msg::decode::variant"]
test result: FAILED. 1 passed; 4 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.12s
```

Fix commit `ae32f31`. The same command then gives:

```text
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.21s
```

The outline gets a `defs` list (outline format 3) with named fields, variants (and their
fields), and items inside `fn`, `const` and `static` bodies, including closures and `const _`
blocks. They are not outline items, so `outline` and `item-diff` do not change. Within a rank,
a field sorts after the others for a qualified name (a path cannot name a field), and an item
inside a body sorts last.

Scorer, base `4ca5269` -> `ae32f31`:

| Measure | reth before | reth after | stateless before | stateless after |
| --- | --- | --- | --- | --- |
| defs plain hit@1 | 0.4722 | 0.6389 | 0.5682 | 0.6136 |
| defs plain hit@any | 0.7500 | 1.0000 | 0.9091 | 1.0000 |
| defs from hit@1 | 0.5833 | 0.7778 | 0.6591 | 0.7273 |
| defs from hit@any | 0.7500 | 1.0000 | 0.9091 | 1.0000 |
| defs qualified hit@1 | 0.9167 | 0.9167 | 0.9333 | 0.9333 |
| refs precision / recall | 0.0321 / 1.0 | 0.0321 / 1.0 | 0.4845 / 1.0 | 0.4845 / 1.0 |

Derivation counters are unchanged, and `bench/itemdiff/score.py --check` passes with the same
scores and counters.


Complete: named fields of structs, unions and struct-like variants; variants; items in bodies, including nested functions and impls. Limits: tuple fields have no name; items made by macros or inside a macro call's token tree are not found. `defs_finds_associated_consts_and_types` passes on base too: associated consts and types were already outline items.

## na-queries-2: `defs` and `refs` read every outline of the tree

Defect: `defs` and `refs` walked every symbol tree node and decoded every outline, whatever the name. On reth every query read 509 nodes and 1414 outlines, over 60 ms even for a name that is nowhere.

Reproduce:

```sh
cargo test --locked --test queries -- reads_only
```

Test-only commit `5d4c1b4`. Output there:

```text
test refs_reads_only_subtrees_that_mention_the_ident ... FAILED
test defs_reads_only_subtrees_that_define_the_name ... FAILED
thread 'refs_reads_only_subtrees_that_mention_the_ident' panicked at tests/queries.rs:325:5:
  left: (12, 15, 2)
 right: (6, 2, 2)
thread 'defs_reads_only_subtrees_that_define_the_name' panicked at tests/queries.rs:299:5:
  left: (12, 15)
 right: (4, 1)
test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 6 filtered out; finished in 0.11s
```

Fix commit `ab0a79a`. The same command then gives:

```text
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 6 filtered out; finished in 0.13s
```

The test commit sits on `eac4583`, which adds `nodes_read`, `outlines_read` and
`blobs_read` to the JSON stats of `defs` and `refs`. The fix gives each symbol tree entry two
Bloom filters (about 12 bits per name, 5 probes): the names `defs` can find under it, and its
identifiers. `defs` and `refs` descend only into entries whose filter has the name. A name
record per node (sorted 64-bit name hashes, store space `names`) lets derivation build a
parent's filters without reading the whole subtree. Node format 2, `INDEX_VERSION` 4.
`Index::outline` also reads the store once instead of twice.

Reads summed over every query the query scorer runs (`defs`, `defs --from`, `defs
Type::name`, `refs`), `eac4583` -> `ab0a79a`:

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
`defs new` 509/1414 -> 341/500; `refs new` 509/1414 -> 463/910. The answers do not change:
the query scorer gives the same scores and derivation counters at both commits, and
`bench/itemdiff/score.py --check` passes with the same scores and counters.

Wall time on reth, warm store, median of 7 runs alternating before and after (Mac17,9, 18
logical CPUs; `uptime` 1-minute load 3.21 before, 3.12 after):

| Query | before | after |
| --- | --- | --- |
| defs stream_with_incoming_pings | 68.5 ms | 10.6 ms |
| defs new | 69.3 ms | 34.0 ms |
| defs NoSharedCapabilities --from crates/net/eth-wire/src/capability.rs | 65.2 ms | 11.4 ms |
| refs NoSharedCapabilities | 65.1 ms | 12.5 ms |
| refs new | 203.3 ms | 184.1 ms |
| refs Nowhere_at_all | 62.5 ms | 10.8 ms |

Cost: a from-scratch reth store grows from 17.9 MB to 24.4 MB (`du -sk`), 6.0 MB of it name
records. Deriving reth from scratch takes 1.51 s before and 1.62 s after (median of 3,
alternating, load about 2.9). The item-diff scorer takes 46.6 s before and 51.1 s after (one
run each, load 3.1 to 4.2): a rebuilt directory node reads the outlines of its unchanged files
and the name records of its unchanged subdirectories. Derivation counters do not change.
`summaries_stay_complete_across_incremental_derivation` checks the filters after an
incremental derivation and after the name records are deleted.


Complete: for `defs` and `refs`. Limits: a name in most subtrees, such as `new`, still reads most outlines; `symbols` matches substrings and cannot use the filters; wall times come from a laptop at load about 3, so the counters are the primary measure.

## na-queries-3: a same-file module outranks the import of its name

Defect: In `mod recover; pub use recover::recover;`, `defs recover --from src/lib.rs` ranked `mod recover` (same file) above the function the file imports. The module is only a path prefix there.

Reproduce:

```sh
cargo test --locked --test queries -- same_file_module
```

Test-only commit `e5cf02c`. Output there:

```text
test defs_prefers_an_import_over_a_same_file_module_of_that_name ... FAILED
thread 'defs_prefers_an_import_over_a_same_file_module_of_that_name' panicked at tests/queries.rs:337:5:
  left: ["src/lib.rs:1 mod recover", "src/recover.rs:1 fn recover"]
 right: ["src/recover.rs:1 fn recover", "src/lib.rs:1 mod recover"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 8 filtered out; finished in 0.07s
```

Fix commit `bf4dd2c`. The same command then gives:

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 8 filtered out; finished in 0.07s
```

When the `--from` file imports the name, a same-file `mod` of that name gets the new rank 3, below the use targets.

Scorer: stateless defs from hit@1 0.7273 -> 0.7500 (`recover_block`); everything else unchanged.


Complete: for `mod` only. Variants and fields were tried too, but lowered reth (a same-file variant used as `Enum::Variant` is the right answer for `FindNode`), so they were left out.

## na-queries-4: a use path into a crate whose dir has another name is not followed

Defect: `use my_fixtures::fixture::load` did not match `crates/fixtures-dir/src/fixture.rs`, because another crate's path matched only by suffix or by crate dir name, and the package name is in Cargo.toml, which is not indexed. An unrelated `load` that sorts first by path won.

Reproduce:

```sh
cargo test --locked --test queries -- another_name
```

Test-only commit `d129a78`. Output there:

```text
test defs_follows_a_use_path_into_a_crate_whose_dir_has_another_name ... FAILED
thread 'defs_follows_a_use_path_into_a_crate_whose_dir_has_another_name' panicked at tests/queries.rs:357:5:
  left: "aaa/src/lib.rs:1 fn load"
 right: "crates/fixtures-dir/src/fixture.rs:1 fn load"
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 9 filtered out; finished in 0.08s
```

Fix commit `15f4fc5`. The same command then gives:

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 0.08s
```

A use path into another crate also matches a candidate whose module path equals the path after the crate name, at the new rank 3, below a crate-dir match.

Scorer: stateless defs from hit@1 0.7500 -> 0.7727 (`eest_fixtures`); everything else unchanged.


Complete: the crate name itself is not checked, so a crate with the same module path and item name also matches at that rank.

## na-queries-5: members of a type the from file imports rank by path only

Defect: With `use crate::b::Beta;` in the `--from` file, `defs len` ranked `Alpha::len` and `Beta::len` both as "same crate", so path order decided.

Reproduce:

```sh
cargo test --locked --test queries -- members_of_types
```

Test-only commit `5d381d3`. Output there:

```text
test defs_prefers_members_of_types_the_from_file_imports ... FAILED
thread 'defs_prefers_members_of_types_the_from_file_imports' panicked at tests/queries.rs:382:5:
  left: "src/a.rs:3 fn Alpha::len"
 right: "src/b.rs:3 fn Beta::len"
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 10 filtered out; finished in 0.07s
```

Fix commit `1cf6766`. The same command then gives:

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 10 filtered out; finished in 0.07s
```

A method, associated item, field or variant whose owning type or trait the file imports gets the new rank 4, "member of an imported name".

Scorer: reth defs from hit@1 0.7778 -> 0.8333; stateless 0.7727 -> 0.7955; everything else unchanged.


Complete: a container segment does not say whether it is a type or an inline module, so an item of an imported inline module counts too. When the file imports several types that all have the name, path order still decides.

## na-queries-6: trait impl items outrank the trait's own item

Defect: `defs get` listed `<Mem as Store>::get` before `Store::get`, by path order, though the impl item implements the name that the trait declares.

Reproduce:

```sh
cargo test --locked --test queries -- trait_impl_items
```

Test-only commit `07ea588`. Output there:

```text
test defs_puts_trait_impl_items_after_the_trait_item ... FAILED
thread 'defs_puts_trait_impl_items_after_the_trait_item' panicked at tests/queries.rs:396:5:
  left: ["src/a.rs:3 fn <Mem as crate::b::Store>::get", "src/b.rs:2 fn Store::get"]
 right: ["src/b.rs:2 fn Store::get", "src/a.rs:3 fn <Mem as crate::b::Store>::get"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 11 filtered out; finished in 0.07s
```

Fix commit `852022b`. The same command then gives:

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 11 filtered out; finished in 0.07s
```

Within a rank, items of `impl Trait for X` sort after the trait's item and inherent items.

Scorer: reth defs from hit@1 0.8333 -> 0.8611; stateless defs plain hit@1 0.6136 -> 0.6364, from 0.7955 -> 0.8409; everything else unchanged.


Complete: ordering only; when the receiver is concrete, rust-analyzer goes to the impl, which now sorts later.

## na-queries-7: `Self::name` and renaming imports find nothing

Defect: `defs Self::new` returned nothing, because `Self` had to equal a container segment. `defs DiskConfig --from f` returned nothing when f has `use crate::b::Config as DiskConfig`: the import was resolved to `Config`, but candidates were filtered by the alias.

Reproduce:

```sh
cargo test --locked --test queries -- self_paths renaming
```

Test-only commit `8529d82`. Output there:

```text
test defs_resolves_self_paths ... FAILED
test defs_follows_a_renaming_import ... FAILED
thread 'defs_resolves_self_paths' panicked at tests/queries.rs:418:5:
  left: []
 right: ["src/a.rs:3 fn A::new", "src/b.rs:3 fn B::new"]
thread 'defs_follows_a_renaming_import' panicked at tests/queries.rs:440:5:
  left: []
 right: ["src/b.rs:1 struct Config"]
test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 12 filtered out; finished in 0.08s
```

Fix commit `7315795`. The same command then gives:

```text
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 12 filtered out; finished in 0.09s
```

`Self::x` finds associated items only, and with `--from` ranks first those of types the file implements. A renaming import adds its original name to the search, counted only where the import points.

Scorer: unchanged (the sample has no `Self` or renamed queries).


Complete: `Self` is not tied to a line, so all associated items of all types the file implements rank alike.

## na-queries-8: `refs Type::name` finds nothing

Defect: `refs` looked up the token `Type::name` and returned nothing for any qualified query.

Reproduce:

```sh
cargo test --locked --test queries -- refs_of_a_qualified
```

Test-only commit `0d86537`. Output there:

```text
test refs_of_a_qualified_field_or_variant_keep_bare_uses ... FAILED
test refs_of_a_qualified_trait_item_keep_generic_paths ... FAILED
test refs_of_a_qualified_name_keep_only_matching_paths ... FAILED
thread 'refs_of_a_qualified_field_or_variant_keep_bare_uses' panicked at tests/queries.rs:491:5:
  left: []
 right: ["src/lib.rs:1", "src/lib.rs:3", "src/lib.rs:4"]
thread 'refs_of_a_qualified_trait_item_keep_generic_paths' panicked at tests/queries.rs:506:5:
  left: []
 right: ["src/lib.rs:2", "src/lib.rs:5", "src/lib.rs:7"]
thread 'refs_of_a_qualified_name_keep_only_matching_paths' panicked at tests/queries.rs:477:5:
  left: []
 right: ["src/a.rs:3", "src/a.rs:4", "src/b.rs:6", "src/b.rs:10"]
test result: FAILED. 0 passed; 3 failed; 0 ignored; 0 measured; 14 filtered out; finished in 0.10s
```

Fix commit `cea0ae6`. The same command then gives:

```text
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 14 filtered out; finished in 0.10s
```

`refs Type::name` finds `name` and keeps paths through `Type` (or `Self` inside an item of `Type`), method calls and field accesses, and the definitions that `defs Type::name` finds. Paths through other types, other `fn name` definitions and bare uses are dropped. Bare uses stay for a field or variant, and every path stays when `Type` is a trait, since `T::name` with `T: Type` looks like any path.

Scorer: unchanged; it runs `refs` unqualified only. Only 2 of the 27 qualified sample identifiers have exact frozen references (`refs_lines` size equal to `refs_count`), so the truth cannot score qualified refs; see the open items.


Complete: syntactic only: method calls cannot be attributed to a type and are all kept; a path through a type alias or a renamed import is dropped.

## na-queries-9: a use path that starts with a module the file declares is read as another crate

Defect: Since edition 2018, `use net::Config` in a file with `mod net;` names that module. `defs` treated `net` as a crate, so with a workspace crate in `crates/net`, that crate's `Config` ranked first.

Reproduce:

```sh
cargo test --locked --test queries -- local_module
```

Test-only commit `437608f`. Output there:

```text
test defs_resolves_a_use_path_that_starts_with_a_local_module ... FAILED
thread 'defs_resolves_a_use_path_that_starts_with_a_local_module' panicked at tests/queries.rs:525:5:
  left: "crates/net/src/lib.rs:1 struct Config"
 right: "src/net.rs:1 struct Config"
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 18 filtered out; finished in 0.07s
```

Fix commit `a9069fd`. The same command then gives:

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 18 filtered out; finished in 0.07s
```

Such a path now resolves from the file's own module, with the reason "use in from file".

Scorer: unchanged.


Complete: for modules declared in the same scope; a path that starts with an imported name (`use foo::Bar; use Bar::X;`) is still read as another crate.

## na-queries-10: `Trait::name` finds no trait impl items

Defect: `defs Default::default` found nothing when the trait is outside the repository, because only the impl's self type qualified `<Wrap as Default>::default`.

Reproduce:

```sh
cargo test --locked --test queries -- by_the_trait_path
```

Test-only commit `437608f`. Output there:

```text
test defs_finds_trait_impl_items_by_the_trait_path ... FAILED
thread 'defs_finds_trait_impl_items_by_the_trait_path' panicked at tests/queries.rs:535:5:
  left: []
 right: ["src/lib.rs:3 fn <Wrap as Default>::default"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 18 filtered out; finished in 0.07s
```

Fix commit `5ee5b84`. The same command then gives:

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 18 filtered out; finished in 0.08s
```

The trait of a trait impl container also qualifies its items.

Scorer: unchanged.


Complete: the test commit is shared with na-queries-9.

## na-queries-11: module-qualified `refs` drop bare uses (regression of na-queries-8 on this branch)

Defect: After `cea0ae6`, `refs net::connect` dropped `connect()` after `use crate::net::connect;`, and `refs crate::connect` dropped paths through `net`. Bare uses were dropped for every qualifier except a field or variant. This defect was never on main.

Reproduce:

```sh
cargo test --locked --test queries -- module_qualified
```

Test-only commit `d0c238b`. Output there:

```text
test refs_of_a_module_qualified_name_keep_bare_uses ... FAILED
thread 'refs_of_a_module_qualified_name_keep_bare_uses' panicked at tests/queries.rs:561:5:
  left: ["src/main.rs:1", "src/main.rs:4", "src/net.rs:1"]
 right: ["src/main.rs:1", "src/main.rs:3", "src/main.rs:4", "src/net.rs:1"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 19 filtered out; finished in 0.07s
```

Fix commit `218cdf8`. The same command then gives:

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 19 filtered out; finished in 0.10s
```

Bare uses stay when the name is an item of a module, and `crate::`, `self::` and `super::` qualifiers keep every path.

Scorer: unchanged.


Complete: an item of an inline module (`mod m { fn x() }`) looks like an associated item, so its bare uses are dropped.

## na-queries-12: `defs` finds nothing for the qualified names it prints

Defect: `defs` prints names such as `Wrap<T>::get` and `<Wrap<Vec<T>> as Default>::default`, but looking them up found nothing: a qualifier segment had to equal a container's type name, and a path was split at every `::`, even inside angle brackets.

Reproduce:

```sh
cargo test --locked --test queries -- qualified_names_it_prints
```

Test-only commit `a405b34`. Output there:

```text
test defs_accepts_the_qualified_names_it_prints ... FAILED
thread 'defs_accepts_the_qualified_names_it_prints' panicked at tests/queries.rs:579:9:
  left: []
 right: ["src/lib.rs:3 fn Wrap<T>::get"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 20 filtered out; finished in 0.09s
```

Fix commit `0e3ca20`. The same command then gives:

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 20 filtered out; finished in 0.11s
```

Paths are split outside angle brackets, and each qualifier segment is reduced to its type name. `refs` uses the same split.

Scorer: unchanged.


Complete: every printed qualified name in the test maps back to its own hit.

## na-queries-13: `refs Self::name` drops `Self::` paths (regression of na-queries-8 on this branch)

Defect: after `cea0ae6`, `refs Self::new` kept the definition but dropped `Self::new()` calls,
because `Self` was compared with the owner of the enclosing impl. This defect was never on
main.

Reproduce:

```sh
cargo test --locked --test queries -- self_path_keep
```

Test-only commit `5fa4ef1`. Output there:

```text
test refs_of_a_self_path_keep_self_paths ... FAILED
thread 'refs_of_a_self_path_keep_self_paths' panicked at tests/queries.rs:641:5:
  left: ["src/lib.rs:3"]
 right: ["src/lib.rs:3", "src/lib.rs:4"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 22 filtered out; finished in 0.05s
```

Fix commit `b719382`. The same command then gives:

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 22 filtered out; finished in 0.05s
```

A `Self` qualifier keeps every `Self::` path. Scorer: unchanged.

Complete: without a position, `Self` is any type, so `Self::new` paths of every impl are kept.

## Rejected

- `defs moved::relocated` finds nothing for a module loaded with `#[path = "other_place.rs"]`,
  and macro-generated items such as `make!(Generated)` are not found. Both are documented
  limits in docs/design.md (`#[path]`, `include!` and macros are not followed).
- `defs NetConfig` without `--from` finds nothing for `pub use net::Config as NetConfig`:
  re-exports are not followed without a `--from` file, a documented limit.
- `#[cfg]` duplicates of one function are both listed. That is correct: both are
  definitions.
- Ranking same-package files (a crate's `tests/`, `benches/` and `examples/` with its `src/`)
  above other crates was tried and left out: it moved no scorer number.
- A `const _: () = { ... }` change is invisible to `item-diff`. That belongs to na-itemdiff
  and went to the ledger.
- Plain `defs` hit@1 for common names (`new`, `from`, `Error`, `default`) stays low. Without a
  use site, no syntactic rule picks one of hundreds of same-named methods.

## Open

- Qualified `refs` cannot be scored: the frozen truth has exact references for 2 of 27
  qualified identifiers. Regenerating the truth with `bench/queries/regen_truth.py` on a cloud
  machine (rust-analyzer, about 8 minutes and 10 GB on reth) would make every `refs_lines`
  exact, and the scorer could then add `refs Type::name` precision and recall.
- Wall-time numbers come from a laptop at load about 3. A quiet-machine timing run of
  `eac4583` against `ab0a79a` is marked as needed.
