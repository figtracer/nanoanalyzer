# Proofs: na-recall

More resolved call edges at the same precision. Branch `swarm/na-recall`, on `origin/main`
28cc152. Code tip ec7b4b2; the commits after it change documents only.

| Claim | Result |
| --- | --- |
| A resolved site is exact | 76331 of 76339 resolved sites agree with rust-analyzer on 5 held-out repositories (99.990%; before: 54855 of 54862). The lowest repository is 99.98%. The 8 that disagree are faults of the reference ([below](#disagreements)). stateless: 2065 of 2065 |
| An `external` answer is never an item of the repository | 0 on the 5 repositories and on stateless |
| More sites resolve | recall, before to after: tokio 0.346 to 0.504, serde 0.290 to 0.316, ripgrep 0.544 to 0.840, axum 0.566 to 0.670, syn 0.210 to 0.305, stateless 0.749 to 0.804. Functions only: 0.245 to 0.508, 0.271 to 0.379, 0.415 to 0.914, 0.423 to 0.687, 0.283 to 0.668, 0.571 to 0.786 |
| Fewer sites are unknown | unknown rate, before to after: tokio 0.521 to 0.372, serde 0.492 to 0.479, ripgrep 0.389 to 0.178, axum 0.518 to 0.471, syn 0.590 to 0.512, stateless 0.303 to 0.264. After counts operators as sites, which before did not |
| `callers` covers more truth sites than sem 0.30.1 | 2604 of 3377 (77.1%; before: 1252, 37.1%) against 70% |
| `callers` misses fewer sites silently than sem 0.30.1 | 16 (before: 71) against 18 |
| No certain caller is refuted | 0 of 1560 |
| Store | reth: 8.33 MB of facts (before: 7.03 MB), +18% |
| Speed | reth on Linux: `callers` 1.18 s cold, 0.12 s warm (before: 1.46 s, 0.12 s); the store reads and git reads of a warm run are the same |

Linux runs: GitHub Actions `ubuntu-latest`, workflow on the `proof/na-recall-*` branches.
Final run: 49128423659 (ec7b4b2): `fmt`, `clippy -D warnings`, `cargo test --locked`, the
scorer tests, `edges.py --check` and `callers.py --check` on the 5 repositories, stateless
and reth. Oracle: rust-analyzer 1.100.1 SCIP indexes with all features, built by the run at
the revisions in `bench/compare/repos.tsv`. `bench/compare/score.py --check` passes locally
(macOS 26.5, arm64): "21 tool and repository scores within 0.005 of the baseline".

`INDEX_VERSION` goes from 28 to 32: the facts have rows for types, expressions, macro rules,
the braces of item macros, and operators.

## What was added

| Step | Commit | Effect, measured by `callers.py` |
| --- | --- | --- |
| Types of receivers from syntax: declared types, constructors, return types, fields, `?`, `.await`, pointers, `Deref`; receivers with bounds dispatch to the trait function; lookup order of rustc | 676b314 | `callers` 1252 to 2048 covered sites |
| Arguments that a `macro_rules!` writes in place; items in the braces of a macro that gives items back; the field of a variant in a pattern; elements | bc8dddf | with e30625a and the fixes below: `callers` 2048 to 2604 covered sites |
| `callers` lists a function named as a value | c2a5f88 | silent misses 71 to 33 |
| `callers` lists an operator that may call the function | 8d4c582 (test), 5f38ff9 | silent misses 33 to 16 |
| Baselines, and `callers.py --check` | ec7b4b2 | |

## Findings

Each has a test-only commit that fails and a fix commit. The failure output is from the run
named, at the test-only commit.

### na-recall-1: a method that a macro declares answered as external

New code (676b314). A method on a type of another crate was `external`, also where a macro
of the repository may declare a trait method of that name for it.

Test `a_method_that_a_macro_may_declare_is_not_external`, f523dc5; fix ab190a3.

```
tests/edges.rs:786
  left: ["external"]
 right: ["unknown: method call"]
```

### na-recall-2: a package that turns off target discovery

Existing code (`src/layout.rs`). `autotests = false`, `autobins`, `autoexamples` and
`autobenches` were not read, so a file under `tests/` was a crate root of its own and a root
of the declared test target: ripgrep had 3465 sites `unknown: differs between crates`.

Test `layout::tests::a_package_that_turns_off_target_discovery`, 29aa170; fix e30625a. Run
49124598787 (the job is green because the step pipes into `tail`; the test fails):

```
thread 'layout::tests::a_package_that_turns_off_target_discovery' panicked at src/layout.rs:813:9:
assertion `left == right` failed
  left: ["src/lib.rs", "tests/tests.rs", "src/bin/tool.rs", "tests/feature.rs", "examples/e.rs"]
 right: ["src/lib.rs", "tests/tests.rs", "examples/e.rs"]
```

### na-recall-3: the scorer counts external sites as items after a wrong answer

Existing code (`bench/compare/edges.py`). A lookup in a `defaultdict` for a symbol of
another crate made that symbol an item of the index, so one disagreement made every later
`external` site of that symbol count as `external_item`: 103 on tokio.

Test `bench/compare/test_edges.py`, 4155be0; fix 4914755. Local:

```
AssertionError: 1 != 0
FAILED (failures=1)
```

### na-recall-4: a name with a twin in the braces of another macro call

New code (bc8dddf). `cfg_a! { use real::S; }` beside `cfg_b! { use mock::S; }`: the first
import was the answer. Both are possible; the answer is `unknown: several definitions`.

Test `a_twin_in_the_braces_of_another_macro_call_makes_the_name_unknown`, 4948c02; fix
08362a7. Run 49126333003:

```
panicked at tests/edges.rs:574:5:
assertion `left == right` failed
  left: "k::real::S"
 right: "unknown: several definitions"
```

### na-recall-5: a method with a twin in the braces of another macro call

New code. tokio's `custom_flags` is declared twice, once in the braces of a macro that is
not read as items. The method resolved to the one that was read.

Test `a_method_with_a_twin_in_the_braces_of_another_macro_call_is_unknown`, c563b84; fix
7383b7b. Run 49126336823:

```
panicked at tests/edges.rs:595:5:
assertion `left == right` failed
  left: ["k::O::flags"]
 right: ["unknown: method call"]
```

### na-recall-6: a trait method on a reference to a reference

New code (676b314). Found by the stateless run (49124664222), 2 sites:
`NodeRef::Cached(rlp_node) => rlp_node.encode(out)` (`crates/zeth-mpt/src/mpt/rlp.rs:418`).
The field is `&RlpNode` and the match is through `&self`, so the receiver is `&&RlpNode`.
rustc takes `impl Encodable for &T` of alloy-rlp before the impl for `RlpNode`. Now a type
keeps every reference that a pattern, an element or a method of the standard library adds,
and a trait impl's method is unknown if the receiver is behind more references than the
method takes.

Test `a_trait_method_on_a_reference_to_a_reference_is_unknown`, 314f0e9; fix 00ebc90. Run
49126341166:

```
panicked at tests/edges.rs:618:5:
assertion `left == right` failed
  left: ["k::A::enc", "k::A::enc", "k::A::enc", "k::A::enc", "k::A::enc", "k::A::enc", "k::A::enc"]
 right: ["unknown: method call", "k::A::enc", "k::A::enc", "k::A::enc", "unknown: method call", "unknown: method call", "unknown: method call"]
```

Limit: `self` in a `&self` function has no reference in the type. A trait method that takes
`self` by value, called on that `self`, resolves to the impl of the type.

### na-recall-7: a module beside its function in the braces of a macro call

New code (08362a7). `cfg_io_std! { mod stdin; pub use stdin::{stdin, Stdin}; }`: the lookup
of the import asked for the module again and gave `unknown`, so 57 `use` leaves of tokio
were `external` (run 49126345708).

Test `a_module_and_its_function_of_the_same_name_in_the_braces_of_a_macro_call`, da2b923;
fix 6761164. Local:

```
panicked at tests/edges.rs:647:5:
  left: "unknown: several definitions"
 right: "k::io::stdin::stdin"
```

### na-recall-8: a use leaf that names one of two cfg twins

Existing code (`src/edges.rs`). A `use` leaf whose type is `unknown: several definitions`
was answered with its value: tokio's `IoStack` is an enum under one `cfg` and a tuple struct
under the other.

Test `a_use_leaf_of_a_name_with_two_types_is_unknown`, 9a8ac99; fix afec4c5. Local:

```
panicked at tests/edges.rs:666:5:
  left: "k::d::T"
 right: "unknown: several definitions"
```

### na-recall-9: an operator that callers does not list

Existing behaviour: `a == b` calls `eq` of an impl, and `callers eq` did not list it. Now an
operator is a site that is `unknown: operator`.

Test `callers_lists_an_operator_that_may_call_the_function`, 8d4c582; fix 5f38ff9. Run
49128418975:

```
panicked at tests/edges.rs:714:5:
  left: []
 right: [(2, 60, "operator")]
```

## Disagreements

8 resolved sites differ from the reference, on tokio (6) and syn (2). All were read.

- tokio `runtime/driver.rs:232` `IoStack(..)`, `runtime/task/mod.rs:646` `SpawnLocation`,
  `runtime/io/registration_set.rs:207` and `runtime/io/scheduled_io.rs:692`
  `super::super::driver`, `runtime/scheduler/current_thread/mod.rs:621` `CurrentThread`: the
  code is under a `cfg` that the index does not build, and the reference names the item of
  the other `cfg`. The answer is the item that the code names.
- tokio `tests/fs_uring_statx.rs:168` `write(..)`: the reference names the `write!` macro
  for a call of the function.
- syn `tests/test_round_trip.rs:66`, `tests/test_unparenthesize.rs:34`: a call of a local
  `fn test`, which the reference names as the `#[test]` attribute.

## Limits

- serde: 11598 sites are `file in no crate`. A macro of another file builds the module tree
  (`crate_root!`); it is not followed.
- A macro that passes its arguments to another macro is not read (`cfg_signal_internal_and_unix!`).
- `callers` does not list a `use` leaf, a name in the tokens of an unread macro, or an
  implicit call (`.await`, `?`, `for`).
- reth is not scored against SCIP: no index was built for it. Its counts are in the results.
- The cargo lock of the machine was held by another session for most of the work, so most
  test-only commits were run on Actions.
