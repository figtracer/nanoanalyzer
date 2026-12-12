# Proofs: verify-na-queries

Independent check of `swarm/na-queries` (tip `eeb0dd0`, base `4ca5269`). Every number here
comes from a run made for this check, with private stores and the target dirs
`target-verify-na-queries` and `target-verify-na-queries-check`. Release binaries were built
at `4ca5269`, `eac4583`, `ab0a79a` and `eeb0dd0`, plus `eeb0dd0` with a scratch switch
(`NA_NO_PRUNE=1` makes `files_where` keep every entry; not committed).

## The 13 findings of na-queries

Each test was run at its test-only commit and at its fix commit, in a separate worktree, with
the command of `docs/proofs/na-queries.md`. All 13 fail at the test-only commit with the
assertion that the proof file quotes, and pass at the fix commit.

| id | test-only | fix | fails | passes | adequate | survives |
| --- | --- | --- | --- | --- | --- | --- |
| 1 fields, variants, body items | `56ff673` | `ae32f31` | yes (4 of 5) | yes | yes | yes, see coverage below |
| 2 every outline read | `5d4c1b4` | `ab0a79a` | yes | yes | yes, exact read counts | yes, see pruning below |
| 3 same-file module | `e5cf02c` | `bf4dd2c` | yes | yes | yes | yes |
| 4 crate dir of another name | `d129a78` | `15f4fc5` | yes | yes | yes | limit: the crate name is not checked (rejected item 3) |
| 5 members of imported types | `5d381d3` | `1cf6766` | yes | yes | yes | yes |
| 6 trait impl items | `07ea588` | `852022b` | yes | yes | yes | yes |
| 7 Self paths, renaming imports | `8529d82` | `7315795` | yes | yes | yes | no: verify-na-queries-2 |
| 8 qualified refs | `0d86537` | `cea0ae6` | yes | yes | yes | no: verify-na-queries-1 |
| 9 local module use path | `437608f` | `a9069fd` | yes | yes | yes | yes |
| 10 trait-qualified impl items | `437608f` | `5ee5b84` | yes | yes | yes | yes |
| 11 module-qualified refs | `d0c238b` | `218cdf8` | yes | yes | yes | no: verify-na-queries-1 (inline modules) |
| 12 qualified names it prints | `a405b34` | `0e3ca20` | yes | yes | yes | yes, 261 printed names |
| 13 refs of Self paths | `5fa4ef1` | `b719382` | yes | yes | yes | yes |

Every test-only commit changes `tests/queries.rs` only. The tests are stacked on the previous
fix, not on `4ca5269`, because they use the earlier fixes.

Item 12: the first three hits with a container of each of 150 reth and 200 stateless sampled
names gave 164 and 97 distinct qualified names. `defs` of each one found at least one hit.

## Pruning soundness

The Bloom filters must never drop a true result. Every query below ran with the pruning
binary and with the same binary under `NA_NO_PRUNE=1`, on one warm store per repository. The
JSON answers were compared without `stats`.

| Set | Queries | Commands (`defs`, `defs --from`, `refs`) | Differ |
| --- | --- | --- | --- |
| reth: 851 drawn (seed 20261212) + 36 sample + 12 sample `Type::name` + 14 edge | 913 | 2725 | 0 |
| stateless: 492 drawn + 44 sample + 15 sample `Type::name` + 14 edge | 565 | 1681 | 0 |
| reth: qualified names printed by `defs` | 164 | 492 | 0 |
| stateless: qualified names printed by `defs` | 97 | 291 | 0 |
| synthetic repo: non-ASCII, raw, 5000-byte, empty, `_`, numeric names, 4000 items in one file | 40 | 120 | 0 |
| total | | 5309 | 0 |

The drawn identifiers are idents weighted by use and uniform over distinct idents, field
names, variants, items indented in bodies, the raw ident `r#type`, renaming-import aliases,
`Type::name` and `Self::name` paths and top-level items, each with its file as `--from`. The
edge names include `type`, `r#type`, `r#fn`, a name that is nowhere, a 300-byte name, `é`,
`日本`, `<Foo as Default>::default`, `Default::default`, `crate::Error`, `Self::new`,
`Vec<T>::new` and `_`.

Against base `4ca5269` (no pruning there): 1319 unqualified `refs` gave the same JSON answer,
and for 1319 plain `defs` every item that base found is also in the branch answer.

Filter edge cases, by a scratch property test of `Bloom` and `name_hash` (not committed):
no false negative for sets of 1 to 200000 names; the empty set contains nothing; the empty
name, `r#type`, `type`, a 100000-byte name, `日本`, `é`, `"\0"` and `_` have distinct hashes
and are all found. False positives over 200000 absent names: 0.06% for 1 name (8-byte
minimum), 0.67% for 7 names, 0.43% to 0.52% for 100 to 200000 names. A filter has 12 bits per
name by construction (`Bloom::new`), at least 8 bytes.

Stores of different builds: base uses `v2-…`, the branch `v4-…`, so they never share
records. Outline and node encodings did not change between `ab0a79a` (where `INDEX_VERSION`
became 4) and `eeb0dd0`, so a store written by any branch build from `ab0a79a` on reads
correctly at the tip. Two fresh stores give the same answers, order and read counters for 1476
stateless commands.

## Coverage of fields and variants

On a synthetic file, `defs` finds no tuple fields, finds `Disc::A` for `A = 1` and no
discriminant, finds union fields, finds fields of a struct-like variant (`日本::東京::r#match`),
fields of a struct inside a `const _` body and inside a `fn` body, and finds nothing for an
enum, a variant or a field written inside a `macro_rules!` body. A raw field `r#type` is found
by `type` and `r#type`.

## Speed and cost

Reads summed over the query scorer's queries (`reads.py`, one fresh store per run):

| Repo | Query | `eac4583` nodes / outlines / blobs | `ab0a79a` and `eeb0dd0` |
| --- | --- | --- | --- |
| reth | defs (36) | 18324 / 50904 / 0 | 1575 / 1561 / 0 |
| | defs --from (36) | 18728 / 50940 / 0 | 1979 / 1597 / 0 |
| | defs Type::name (12) | 6108 / 16968 / 0 | 1051 / 1255 / 0 |
| | refs (36) | 18324 / 50904 / 4015 | 2861 / 4038 / 4015 |
| stateless | defs (44) | 1584 / 2156 / 0 | 274 / 106 / 0 |
| | defs --from (44) | 1984 / 2200 / 0 | 674 / 150 / 0 |
| | defs Type::name (15) | 540 / 735 / 0 | 106 / 57 / 0 |
| | refs (44) | 1584 / 2156 / 286 | 409 / 288 / 286 |

These are the numbers of the na-queries proof. Derivation counters are the same at `4ca5269`,
`eac4583`, `ab0a79a` and `eeb0dd0` (reth: blobs parsed 1412, reused 2, nodes built 624;
stateless: 49, 0, 44). Store size from scratch, `du -sk`: reth 17092 KB at `4ca5269`, 17852 KB
at `eac4583`, 24428 KB at the tip (5952 KB of name records); stateless 468, 488 and 728 KB.
Against main the reth store grows by 43%, not a third: design.md's "18 MB" is the `eac4583`
size.

The item-diff scorer passes `--check` with the tip binary: same scores, same counters
(blobs parsed 547, reused 1265, nodes built 621, reused 1858, nodes read 1176, outlines read
1073). Wall time, one run each, load 1.7 to 2.6: base 42.3 s (user 32.4 s), this branch
47.2 s (user 35.2 s). That is the same direction as the claimed 46.6 s to 51.1 s.

## Holdout

The ranking rules were tuned on the 80 sample identifiers. `bench/queries/holdout/` adds 30
reth and 15 stateless use sites drawn with seed 20261212 by `draw.py` and resolved by hand
(reasoning per line; skipped draws listed with the reason). `bench/queries/holdout/score.py`:

| Repo | Mode | `4ca5269` hit@1 / hit@any | `eeb0dd0` hit@1 / hit@any |
| --- | --- | --- | --- |
| reth (30) | defs --from | 0.5667 / 0.7667 | 0.8000 / 1.0000 |
| | defs | 0.5667 / 0.7667 | 0.6333 / 1.0000 |
| stateless (15) | defs --from | 0.8000 / 0.8667 | 0.9333 / 1.0000 |
| | defs | 0.7333 / 0.8667 | 0.8000 / 1.0000 |

The branch is clearly better on the holdout. Most of the gain is coverage: 7 reth and 2
stateless truths are fields, variants or a field of a struct in a body, which base cannot
find. On the 23 reth use sites that base can find, `--from` hit@1 goes from 17 to 18: the
ranking rules win 3 (`Transaction`, `ChainSpec`, `snap_2`; `builder` moves from 6 to 2) and
lose 2 (`EthereumPayloadBuilder` and `NodeRecord` move from 1 to 2). On the 13 stateless ones
it stays 12. So the ranking rules generalize, but with a smaller gain than the sample shows:
there, reth `--from` hit@1 goes from 0.7778 at `ae32f31` (coverage only) to 0.8611 at the tip,
and plain hit@1 is 0.6389 at both.

## verify-na-queries-1: qualified `refs` drop bare uses of items of inline modules and function bodies

Defect: `refs m::f` kept bare uses only when `defs` found an item with no owner type. A
container does not tell a type from an inline module or an enclosing function, so `fn f` of
`mod m { .. }`, or a `fn helper` inside `fn outer`, counted as a method, and every bare use
was dropped. `use net::connect; connect();` lost the call, and a body item lost every use
more than two lines below its definition. Same root cause as the gap in na-queries-8 and 11.

Reproduce:

```sh
cargo test --locked --test queries -- keep_bare_uses
```

Test-only commit `fbc40f6`. Output there:

```text
test refs_of_an_inline_module_item_keep_bare_uses ... FAILED
test refs_of_a_body_item_keep_bare_uses ... FAILED
thread 'refs_of_an_inline_module_item_keep_bare_uses' panicked at tests/queries.rs:654:5:
  left: ["src/lib.rs:2", "src/lib.rs:4", "src/lib.rs:7"]
 right: ["src/lib.rs:2", "src/lib.rs:4", "src/lib.rs:6", "src/lib.rs:7"]
thread 'refs_of_a_body_item_keep_bare_uses' panicked at tests/queries.rs:673:5:
  left: ["src/lib.rs:2"]
 right: ["src/lib.rs:2", "src/lib.rs:5"]
test result: FAILED. 2 passed; 2 failed; 0 ignored; 0 measured; 21 filtered out; finished in 0.12s
```

Fix commit `0d6e202`. The same command then gives:

```text
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 21 filtered out; finished in 0.13s
```

`DefHit` gets `member`: the item is a field, a variant, or has an owner whose container
segment is not a `mod`, `fn`, `const` or `static` of the same outline at the same place (or
`_`, a `const _` body). `refs` keeps bare uses when a definition is not a member. Limit: a
type and a `mod` or `fn` with the same name in the same scope count as the module or body.
Scores and counters of both query scorers and the holdout are unchanged; on the 120 sampled
`Type::name` and `Self::name` queries of both repositories no `refs` answer changed.

## verify-na-queries-2: `defs Self::name` finds items of inline modules and function bodies

Defect: `Self::x` names an associated item, but `defs Self::new` also listed `fn new` of
`mod inner { .. }` and a `fn new` inside a function body, for the same reason as
verify-na-queries-1. On reth, `Self::Block` and `Self::Provider` listed the type aliases
`tests::Block` and `tests::Provider` of `mod tests`.

Reproduce:

```sh
cargo test --locked --test queries -- skip_items_of_inline
```

Test-only commit `9d55f2c`. Output there:

```text
test defs_of_a_self_path_skip_items_of_inline_modules ... FAILED
thread 'defs_of_a_self_path_skip_items_of_inline_modules' panicked at tests/queries.rs:687:5:
  left: ["src/lib.rs:3 fn A::new", "src/lib.rs:6 fn inner::new", "src/lib.rs:9 fn outer::new"]
 right: ["src/lib.rs:3 fn A::new"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 25 filtered out; finished in 0.06s
```

Fix commit `fdb7094`. The same command then gives:

```text
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 25 filtered out; finished in 0.06s
```

A `Self::` query skips hits that are not members (see verify-na-queries-1). Same limit.
Scores and counters of both query scorers and the holdout are unchanged.

## Rejected

- A newtype variant `X(X)` and the type `X` tie at one rank and sort by path, so
  `defs NodeRecord --from crates/net/network/src/trusted_peers_resolver.rs` puts
  `AnyNode::NodeRecord` first (holdout rank 1 at base, 2 at the tip). Demoting variants within
  a rank was tried: holdout reth `--from` 0.8000 to 0.8333 and plain 0.6333 to 0.6667, sample
  stateless plain 0.6364 to 0.6591, but sample reth plain 0.6389 to 0.6111, because the frozen
  truth of `FindNode` is the variant `Discv4Event::FindNode`. A tie-break preference, not a
  defect.
- A same-file variant ranks "same file" above the import of its name, although a variant is
  not in scope by its bare name (stateless `StatelessValidationError --from
  crates/stateless-validator-reth/src/guest/error.rs`). Shadowing it like a same-file module
  gave sample stateless `--from` 0.8409 to 0.8636 but reth `--from` 0.8611 to 0.8333: the
  frozen truth of `FindNode --from crates/net/discv4/src/lib.rs` is the same-file variant,
  used there as `Discv4Event::FindNode`. Not clearly better; left as is.
- Rank 3, "use path in a crate of another name", does not check the crate name, so any crate
  root item of that name matches. `EthereumPayloadBuilder --from
  crates/ethereum/node/tests/e2e/executor_replay.rs` ranks the builder of
  `crates/ethereum/payload` first, while the import is `reth_node_ethereum`'s, which is
  re-exported and not followed. On the holdout the rule puts `Transaction` first (rank 15 at
  base) and loses this case; the package name is not in the outlines (documented in the code).
- Store size: design.md says the store grows "about a third (reth: 18 MB to 24 MB)". From main
  it is 17.1 MB to 24.4 MB (43%). The third is relative to `eac4583`. A wording point.
