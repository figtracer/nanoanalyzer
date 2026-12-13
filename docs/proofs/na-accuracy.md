# Proofs: na-accuracy

Accuracy of nanoanalyzer on held-out repositories, against oracles that share no code with
it, and the comparison with sem in `docs/results.md`. Branch `swarm/na-accuracy`, from
`origin/main` 3ee87f0. Local runs: macOS 26.5 (arm64), rustc 1.98.0. Linux run: workflow
`.github/workflows/proof.yml` on `proof/na-accuracy-final`, run 49096301256.

## Accuracy

Held-out repositories at the revisions in `bench/compare/repos.tsv`. defs, refs and symbols
against rust-analyzer 1.100.1 SCIP indexes (run 49090759674, `proof/na-accuracy-scip`);
item-diff against the syn oracle in `bench/compare/oracle/` on the 220 commits of
`bench/compare/commits.tsv`.

| Repository | defs R | defs P | hit@1 `--from` | refs P | refs R | symbols P | symbols R | item-diff P | item-diff R |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| tokio | 0.907 | 0.955 | 0.417 | 0.895 | 1.000 | 0.910 | 0.844 | 1.000 | 1.000 |
| serde | 0.880 | 0.992 | 0.580 | 0.916 | 0.888 | 0.972 | 0.694 | 1.000 | 0.961 |
| ripgrep | 0.844 | 0.985 | 0.597 | 0.930 | 1.000 | 0.980 | 0.912 | 1.000 | 1.000 |
| axum | 0.913 | 0.979 | 0.607 | 0.890 | 1.000 | 0.948 | 0.727 | 0.993 | 1.000 |
| syn | 0.780 | 0.974 | 0.073 | 0.920 | 1.000 | 0.956 | 0.826 | 1.000 | 1.000 |
| reth | | | | | | | | 1.000 | 1.000 |
| stateless | | | | | | | | 1.000 | 1.000 |

refs here is `refs NAME` on 150 sampled names against every occurrence of that name;
symbols is `symbols NAME` against the item definitions of that name. The defs, hit@1 and
item-diff columns come from `bench/compare/`; refs and symbols from scratch scripts on the same
indexes.

Every disagreement has a cause:

- defs misses: items in calls of macros defined in another file (serde 181, ripgrep 852, axum
  288, syn 1172, tokio 979), files under a symlink (serde 327) and `extern crate` (25 in
  all). All are documented limits. Proposal to r15-na in the ledger: list the items of a
  brace macro call whose tokens parse as items, for defs only.
- defs false hits: `mod x;` declarations, `#[cfg]` variants and files rust-analyzer does
  not index. Oracle artifacts.
- hit@1: re-exports (a documented limit), methods of the same name on other types, items of
  the same name in the `--from` file. syn is low because most of its uses resolve to items in
  macro calls.
- refs false hits: names in `macro_rules!` bodies, macro calls and attributes, and inactive
  `#[cfg]` code. Misses: symlinks (serde). refs matches by name, as documented.
- symbols misses: items in function bodies (defs lists them, symbols does not), items in
  macro calls, symlinks.
- item-diff: serde 97168d3a, where nanoanalyzer pairs a moved file that git's 50% rename
  does not; axum 9ec85d69, a method moved between two impls of one type. Both documented.
  One of 289 cosmetic items is reported: reth df1157bf, an impl of a key that already
  existed, added, which is a real change. Before na-accuracy-1, serde 8e1ae685 also gave
  removals and additions for every impl whose lifetime clippy elided.

## Findings

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| na-accuracy-1 | an impl whose header lost or gained only a lifetime (`impl<'a> Tr for &'a A` to `impl Tr for &A`, `dyn Tr + 'a` to `dyn Tr`), as clippy's `needless_lifetimes` fix does, was a removal and an addition of the impl and every item in it, not a signature change | `an_elided_lifetime_in_an_impl_header_is_a_signature_change` (itemdiff) | 4d7437e | 89d626c |

The fix drops lifetimes, and a `+` before them, from the loose matching key
(`strip_generics`, also the key of moves). Stored data does not change, so `INDEX_VERSION`
stays 26. `&'a A` and `A` still differ.

## Reproduction

Local, at the test-only commit and at the fix:

```
== 4d7437e an_elided_lifetime_in_an_impl_header_is_a_signature_change
thread 'an_elided_lifetime_in_an_impl_header_is_a_signature_change' (2461300) panicked at tests/itemdiff.rs:452:5:
  left: ["-impl Expected for &'a str", "-<&'a str as Expected>::fmt", "-impl Display for Expected + 'a", "-<Expected + 'a as Display>::fmt", "-impl SeqAccess for &'a mut A", "-<&'a mut A as SeqAccess>::next", "+impl Expected for &str", "+<&str as Expected>::fmt", "+impl Display for Expected + '_", "+<Expected + '_ as Display>::fmt", "+impl SeqAccess for &mut A", "+<&mut A as SeqAccess>::next"]
 right: ["~impl Expected for &str s=true b=false a=false", "~impl Display for Expected + '_ s=true b=false a=false", "~impl SeqAccess for &mut A s=true b=false a=false"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 47 filtered out; finished in 0.00s
== 89d626c
cargo test --locked --test itemdiff: 47 passed; 0 failed; 1 ignored
```

Linux, run 49096301256 (rustc 1.100.1): `repro (4d7437e, fail)` prints the same panic at
tests/itemdiff.rs:452:5 and `cargo test exit 101`; `repro (HEAD, pass)` prints `1 passed`
and `cargo test exit 0`; `suite` passes fmt, clippy and `cargo test --locked`; `bench` runs
the three scorers with `--check` on reth and stateless, `bench/compare/score.py --check`, and
rebuilds `truth.json.gz` byte for byte with `oracle.py`.
