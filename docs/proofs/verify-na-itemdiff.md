# Proofs: verify-na-itemdiff

Independent check of `swarm/na-itemdiff` (tip 74967cd, base 4ca5269), on branch
`swarm/verify-na-itemdiff`. Every test run used this section's own target dir
(`target-verify-na-itemdiff`) and ran as `cargo test --locked --test <file> <name> -- --exact`
at the named commit. Output is trimmed to the test, panic, assertion and result lines.

## The 10 na-itemdiff findings

Each test-only commit was checked out and run, then its fix commit.

| id | test | test-only commit | fix commit | adequate | survives |
| --- | --- | --- | --- | --- | --- |
| 1 | `one_element_tuple_comma_is_a_change` | 8d7468b: FAILED, `left: []` | 8bae953: ok | yes for expressions, types, patterns | no: `-> (u8,)` and `=> (x,)` in a token tree were still dropped (verify-na-itemdiff-2) |
| 2 | `trailing_comma_in_generic_lists_is_not_a_change` | 07b4fba: FAILED, 3 signature changes | d9dd8a9: ok | yes | no: any `>` ended a trailing comma, also a plain `>` in a token tree (verify-na-itemdiff-3) |
| 3 | `items_generated_by_a_local_macro_are_not_removed` | ed4d5cf: FAILED, `-V1`, `-V3` | ec6f4cb: ok | yes | no: the expander could pick a later rule and invent items (verify-na-itemdiff-4), and expanded outside the textual scope (verify-na-itemdiff-5) |
| 4 | `items_moved_to_another_file_are_moves` | c291e5e: FAILED, 3 `-` and 3 `+` | 8ecff9e: ok | yes | yes, see Rejected for the key without a module path |
| 5 | `generated_items_are_named_like_written_items` | 712945d: FAILED, `Vec <T >` | dd6c03d: ok | yes | yes |
| 6 | `match_arm_braces_from_rustfmt_are_not_a_change`, `closure_braces_from_rustfmt_are_not_a_change` | 56b9fd6, cca41ff: FAILED, one body change each | 9813b1f: both ok | yes | yes |
| 7 | `semicolon_after_a_final_return_is_not_a_change` | 08d0726: FAILED (and still at 9813b1f) | 78e4bd5: ok | yes | yes |
| 8 | `unnamed_consts_are_compared` | a24de5d: FAILED, `left: []` | cc6b878: ok | yes | yes |
| 9 | `item_diff_does_not_mark_removals_for_a_macro_that_the_file_does_not_call` (tests/index.rs) | 25b07e2: FAILED, `!diff.files[0].macros_changed` | 7c9e0b3: ok | yes | yes |
| 10 | `optional_comma_after_a_block_arm_is_not_a_change` | a1a5ebf: FAILED, `A => {},` | b7e4c8f: ok, and the arm brace test still passes | yes | yes |

Each test-only commit touches only `tests/itemdiff.rs` or `tests/index.rs`. The failure
output matches the proofs in `na-itemdiff.md`.

## Truth edits

`git diff 4ca5269..swarm/na-itemdiff -- bench/itemdiff/truth bench/itemdiff/baseline.json`,
each line checked against the commit's own diff.

- stateless ed189a5193, `DBErrorMarker for WitnessDbError`: correct. The impl line is the same
  in the deleted `crates/stateless/src/error.rs` and the new `crates/tries/src/error.rs`.
- stateless ed189a5193, `enum WitnessDbError` as `>` with `attrs`: correct. Same variants,
  same field types, same order. The changes are the doc line, the derive (`thiserror::Error`
  added), `#[error(..)]` on each variant and `#[from]` on the `Rlp` field: all attributes.
  The explicit `Display`, `Error` and `From` impls that the derive replaces stay `-`.
- stateless ed189a5193, `trait StatelessTrie` as `>` with `attrs`: correct. It left
  `crates/stateless/src/trie.rs` (renamed to `crates/tries/src/default.rs`) for
  `crates/tries/src/lib.rs`. The header `pub trait StatelessTrie: core::fmt::Debug` is the
  same; the doc line changed.
- `StatelessTrie::account` and `::storage` as `>` with `attrs`: correct. Same signatures;
  the doc comments changed.
- `StatelessTrie::new` and `::calculate_state_root` as `>` with `attrs,signature`: correct.
  The docs changed and the error type went from `StatelessValidationError` to
  `StatelessTrieError`. No body (declarations).
  So all 7 are the same item moved, with an unchanged body; the attribute and signature
  changes are recorded.
- reth 94cda3c9c3, dropped `~ .../exex/remote/src/exex.rs fn main body`: correct. The only
  edit in `main` is `async move |ctx| { Ok(remote_exex(ctx, notifications)) }` to
  `async move |ctx| Ok(remote_exex(ctx, notifications))`. A closure body block with only a
  tail expression and no statements gives the same value, and the closure is the function body
  scope for temporaries either way, so drop order does not change. The other edit in that file
  (`tokio::spawn` to `reth_concurrency::_async::spawn`) is in `subscribe`, which stays `~`.
- stateless edc6685645: no truth row changed, only the comment. The baseline's `reported`
  went from 9 to 5. Checked: the macro's template has the same derive, `#[ssz(..)]`, field
  list and order as the four written structs, and the call arguments add the fields each
  version had. So the 4 former false positives were false.

No truth edit is wrong.

## verify-na-itemdiff-1: `score.py --check` passed a one-item loss

Defect: `--check` allowed a 0.005 drop in precision or recall over all commits, and did not
compare which entries were wrong. With 3516 truth entries, a lost entry (recall 0.9997) or a
new false positive passed, and so did a wrong change type, since change-type accuracy was not
checked at all.

Reproduce: `python3 bench/itemdiff/test_score.py`

Test-only commit `9e066a6`:

```text
FAIL: test_a_false_negative_of_the_baseline_that_goes_away_fails (__main__.Check.test_a_false_negative_of_the_baseline_that_goes_away_fails)
FAIL: test_a_wrong_change_type_fails (__main__.Check.test_a_wrong_change_type_fails)
FAIL: test_another_false_negative_with_the_same_counts_fails (__main__.Check.test_another_false_negative_with_the_same_counts_fails)
FAIL: test_one_more_false_negative_fails (__main__.Check.test_one_more_false_negative_fails)
FAIL: test_one_more_false_positive_fails (__main__.Check.test_one_more_false_positive_fails)
Ran 7 tests in 0.009s
FAILED (failures=5)
```

For example, one more FN gave
`check passed: precision 1.0000 (baseline 1.0000), recall 0.9997 (baseline 1.0000), counters unchanged`.

Fix commit `15f7e6d`: `Ran 7 tests ... OK`. The baseline now holds, for each commit, the
sorted lists `fp`, `fn` and `wrong` (all empty today), and `--check` fails on any entry that
is new or gone in one of them, on any change of `truth`, `reported`, `tp`, `op_ok`,
`changed_tp` or `types_ok`, on any counter change, and on a baseline commit of a given
repository that did not run. Each failure names the commit and the entry, for example
`CHECK FAILED: reth-94cda3c9c3: new FN: ~ docs/x.rs  fn main [body]`. An improvement fails too,
so a truth or tool change needs `--update` on purpose. The tests also show that the current
baseline passes and that a counter change still fails. `bench.yml` runs the test. The new
lists were added to baseline.json from a full run of the branch tip binary, whose exact check
passed (all 35 commits, FP 0, FN 0, wrong 0).

## verify-na-itemdiff-2: the tuple comma after `->` or `=>` in a token tree was dropped

Defect: in a token tree, `->` and `=>` are two tokens. The rule of na-itemdiff-1 took the `>`
before a parenthesized group as the end of a turbofish call, so `fn f() -> (u8,)` in a
`macro_rules!` body, `|| -> (u8,)` in macro arguments, and `_ => (x,)` in a `match` inside
macro arguments hashed like `(u8)` and `(x)`. The type or value changed and nothing was
reported.

Reproduce: `cargo test --locked --test itemdiff one_element_tuple_comma_after_an_arrow_in_a_token_tree_is_a_change -- --exact`

Test-only commit `2542964`:

```text
test one_element_tuple_comma_after_an_arrow_in_a_token_tree_is_a_change ... FAILED
assertion `left == right` failed: macro_rules! m { () => { fn f() -> (u8,) { g() } }; }
  left: []
 right: ["~m s=false b=true a=false"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 11 filtered out; finished in 0.00s
```

Fix commit `af0a834`: `... ok`. A `>` right after `-` or `=` no longer counts as a call. The
test also checks that `f::<u8>(x,)` in a token tree is still a call. The fix bumps
`INDEX_VERSION` to `4-...`, since body hashes change.

## verify-na-itemdiff-3: a comma before a plain `>` in a token tree was dropped

Defect: the body hash dropped a comma before any `>` token. Outside macros only a generic list
has `,>`, but in a token tree `>` is a plain token, so `cmp!(a, > b)` hashed like
`cmp!(a > b)`. The na-itemdiff-2 proof says `a, > b` "is untouched"; in a token tree it was not.

Reproduce: `cargo test --locked --test itemdiff comma_before_a_comparison_in_a_token_tree_is_a_change -- --exact`

Test-only commit `b5f693e`:

```text
test comma_before_a_comparison_in_a_token_tree_is_a_change ... FAILED
  left: []
 right: ["~m s=false b=true a=false"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 12 filtered out; finished in 0.00s
```

Fix commit `a617c70`: `... ok`. The comma is dropped only before a `>` whose parent is a
generic parameter or argument list, in the body hash and in signatures.
`trailing_comma_in_generic_lists_is_not_a_change` and the synthetic edits still pass. Limit: a
trailing comma before a generic `>` inside macro arguments now counts, as it did on the base.

## verify-na-itemdiff-4: the expander picked a later rule and invented items

Defect: the multi-token fragments ended early. `$t:ty` stopped at the `[` of `&'static [u8]`
or `&mut [u8; 4]`, and `$e:expr` stopped at a comma inside closure parameters (`|a, b| a`) or
a turbofish (`HashMap::<K, V>::new()`). The rule rustc uses then failed, and a later rule
matched, so the outline listed items that rustc never generates (`struct Other` instead of
`struct A`). A generated item that does not exist can hide a real removal of the written item
with that name.

Reproduce: `cargo test --locked --test itemdiff a_fragment_cut_short_does_not_select_a_later_rule -- --exact`

Test-only commit `8a566ed`:

```text
test a_fragment_cut_short_does_not_select_a_later_rule ... FAILED
assertion `left == right` failed
  left: ["Other", "Other"]
 right: ["A", "B"]
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 13 filtered out; finished in 0.00s
```

Fix commit `379c72a`: `... ok`. A `[` group ends a type only after a token that can end one
(a name, `Self`, `_`, `>`, `!`, or a `(` or `[` group). An `expr` skips the parameters of a
closure that starts it (after `move`, `async` or `static`), and an `expr` or `pat` tracks the
generic lists of a turbofish or a leading qualified path. An `expr` with another `|` at the
top, as in `f = |a, b| a`, may hold a closure that cannot be told from the operator, so the
expansion stops there and never tries a later rule. The test also checks
`enc!(u8, &[u8], Vec<u8>)`, which did not expand before and now gives the three impls. Limit:
other inputs that rustc's parser ends somewhere else (for example a `<` comparison in a `ty`)
can still end a fragment early; the expander was not checked against rustc on a corpus.

## verify-na-itemdiff-5: a macro expanded outside its textual scope

Defect: macros were looked up by container path. That path names an impl or a trait like a
module, and does not tell two `#[cfg]` modules of one name apart. A `macro_rules!` of
`mod Foo` therefore expanded in `impl Foo`, and one of `#[cfg(a)] mod x` in
`#[cfg(not(a))] mod x`, where rustc does not see it, and listed invented items.

Reproduce: `cargo test --locked --test itemdiff a_macro_is_expanded_only_in_its_textual_scope -- --exact`

Test-only commit `a81f242`:

```text
test a_macro_is_expanded_only_in_its_textual_scope ... FAILED
assertion `left == right` failed
  left: ["Foo::invented"]
 right: []
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 14 filtered out; finished in 0.00s
```

Fix commit `356c71d`: `... ok`. Each inline module gets its own scope id while it is walked;
a macro records the scopes it was defined in, and a call expands it only inside them. The test
checks that the macro still expands in its module, in an impl there and in a nested module.
Impact is low: both cases need a module and a type, or two modules, of the same name.

## verify-na-itemdiff-6: JSON with moves still said version 1

Defect: `docs/cli.md` says a change to what a value means increments `version`. On the base,
a moved item was a `-` in the old file and a `+` in the new one. On na-itemdiff it is one `>`
entry, the `-` is gone, the totals no longer count it as added and removed, and a modified file
whose only change moved out is not listed. A consumer of version 1 that handles `+`, `-` and
`~` sees the item vanish. The scorers did not check the version.

Reproduce: `cargo test --locked --test itemdiff json_output_with_moves_is_version_2 -- --exact`
and `cargo test --locked --test index cli_json_output -- --exact`

Test-only commit `3d4cd38`:

```text
thread 'json_output_with_moves_is_version_2' panicked at tests/itemdiff.rs:601:5:
{"version":1,"command":"item-diff","from":"HEAD~1","to":"HEAD","files":[{"path":"src/b.rs","status":"modified", ...
test cli_json_output ... FAILED
  left: "{\"version\":1,\"command\":\"item-diff\", ...
 right: "{\"version\":2,\"command\":\"item-diff\", ...
```

Fix commit `71fa957`: both `... ok`. `JSON_VERSION` is 2 for every command (one schema
version), and docs/cli.md lists what version 2 changed in `item-diff` and that the other
commands did not change. `bench/benchlib.py` now exits when the binary writes a version other
than 2, so both scorers check it.

## Known limit: a trailing comma in macro arguments that the macro tells apart

`m!(x)` and `m!(x,)` hash the same, also for a local macro with rules `($a:expr)` and
`($a:expr,)` that expand differently. This was so on the base too. Keeping the comma would
make rustfmt's vertical layout of macro arguments (which adds a trailing comma) a change, and
telling the two apart needs the macro's rules at hashing time. Test
`trailing_comma_in_macro_arguments_that_the_macro_distinguishes_is_a_change` is `#[ignore]`d
(commit `574d21d`); run with `--ignored` it gives `left: []`,
`right: ["~f s=false b=true a=false"]`. Documented in docs/design.md.

## Attacks on the rules that make edits silent (no defect)

Each was run through `diff_outlines`; each gave the body change it should:

- match arm `_ => x,` against `_ => { let y = 1; x }` and `_ => { use a::x; x }`;
- closure `|v| { a; b }` against `|v| a; b`;
- `{ return x; -1 }` against `{ return x -1 }`, and `return x; g()` against `return x g()`;
- `(a)` against `(a,)` in a `let` pattern, and `Vec<(u8)>` against `Vec<(u8,)>`;
- a closure with a return type, `|| -> u8 { x }` against `|| -> u8 { { x } }`;
- `A => { x }.len(),` against `A => x.len(),` (the block moves `x`).

`0 => {} -1 => g()` against `0 => {}, -1 => g()` and `loop { break 5; }` against
`loop { break 5 }` gave no change, which is right. Match arm bodies and closure bodies are
temporary scopes of their own, so the braces rustfmt adds do not change drop order.

## Rejected

- Move key without a module path: `impl Default for Config` removed from crate x and an
  identical one added for another `Config` in crate y shows as `> ... from crates/x/...`. The
  output still names the file the item left, so no change is hidden. By design: the key is
  kind, container, name and body hash, as documented.
- `fn T::f(&self) -> u8;` moved to a trait of the same name with another signature shows as a
  move with `[signature]` and both signatures. Shown, not hidden.
- A move with a new body stays `-` plus `+`, and two identical candidates stay `-` plus two
  `+`: documented in docs/design.md.

## Checks at the branch head (71fa957 code)

Load 3.08 at the start of the scorer runs and 4.00 at the end. Release binary of this branch,
fresh private stores.

- `cargo fmt --all --check`: clean. `cargo clippy --all-targets --locked -- -D warnings`: clean.
- `cargo test --locked`: index 17 passed; itemdiff 16 passed, 1 ignored (the known limit);
  synth_edits 1 passed.
- `SYNTH_SAMPLES=40 cargo test --release --locked --test synth_edits`: 1 passed, 5.36 s.
- `python3 bench/itemdiff/test_score.py`: 7 tests OK.
- `bench/itemdiff/score.py --reth /Users/gustavo/dev/reth-28564 --stateless /Users/gustavo/dev/stateless --bin <release> --check`:

  ```text
  commits 35  truth 3516  reported 3516
  precision 1.0000  recall 1.0000  op accuracy 1.0000  change-type accuracy 1.0000
  counters: blobs_parsed 547, blobs_reused 1265, nodes_built 621, nodes_reused 1858, nodes_read 1176, outlines_read 1073
  check passed: every commit matches the baseline: precision 1.0000 (baseline 1.0000), recall 1.0000 (baseline 1.0000), counters unchanged
  ```

  The same exact check passed with the na-itemdiff tip binary (74967cd), so the claim of
  precision 1.0 and recall 1.0 over 35 commits holds, now with no tolerance.
- `bench/queries/score.py` with the same arguments:
  `check passed: no score dropped by more than 0.005, counters unchanged`.

## Notes for the coordinator

- `INDEX_VERSION` is `4-...` here (token hashing rules changed after na-itemdiff's `3-...`).
  Take one version above all branches at merge.
- `JSON_VERSION` is 2 for all commands. A branch that changes another command's JSON can share
  the bump.
