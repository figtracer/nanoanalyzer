# Proofs: na-sound

A certain answer of the resolver (`resolved`, `dispatch`, `external`) must be what rustc
picks. Branch `swarm/na-sound`, on `origin/main` 9293191.

| Claim | Result |
| --- | --- |
| Defects found and fixed | 22, each with a test-only commit that fails and a fix commit ([list](#defects)) |
| Differential fuzz against rustc | 0 wrong of 133898 certain answers, 536155 sites, 35438 compiling crates (40000 seeds) at 1852774 on Linux, run 49141172888; the same seeds found 11 wrong at 6f02d06 |
| Precision on 5 repositories | unchanged: 99.98% to 100% (8 disagreements, all faults of the reference, [below](#disagreements)) |
| Recall | down by at most 0.19 points per repository ([table](#precision-and-recall)) |

Local runs: macOS 26.5 (arm64), rustc stable. Linux runs: GitHub Actions `ubuntu-latest`,
workflow `.github/workflows/proof.yml` on the `proof/na-sound-*` branches. Oracle for the
repositories: rust-analyzer SCIP indexes with all features, at the revisions in
`bench/compare/repos.tsv`.

Facts `FORMAT` goes from 10 to 16: trait supertraits, the bounds of an impl's `Self`,
statement macro bindings, the items of macro rules, statement macro calls of blocks, the
references of `self`.

## Method

- Ground truth: every function a call can reach is `#[deprecated(note = "ID")]`; rustc's
  warning at the call names the function it picked. No warning means rustc picked a function
  of another crate.
- Each defect: a fixture confirmed with rustc, a test in `tests/edges.rs` that fails at the
  test-only commit, then the fix.
- `bench/fuzz/edges_fuzz.py`: seeded random crates (structs, traits with supertraits and
  defaults, inherent impls, impls for `&T`, `Box<T>`, blankets, impls for some arguments of a
  generic type, `Deref`, `Iterator`, modules, globs, renames, local items, statement macros,
  closures, patterns, loops). rustc gives the truth; statements, imports, derives and impls
  that do not compile are dropped. A certain answer that differs is wrong.

```
python3 bench/fuzz/edges_fuzz.py --bin target/release/nanoanalyzer --seeds 0:5000 --jobs 2 --out DIR
```

## Fuzz

| run | code | seeds | crates that compile | sites | certain | wrong |
| --- | --- | --- | --- | --- | --- | --- |
| local | 74b6f8c | 0:40 | 33 | 588 | 184 | 3 (defects 14, 15) |
| local | 5dcd0d3 | 0:300 | 236 | 3921 | 1310 | 1 (defect 16) |
| local | 340f5eb | 0:300 | 194 | 3101 | 922 | 3 (defects 17, 18) |
| local | 229d8dd | 0:600 | 384 | 6132 | 1769 | 0 |
| local | 229d8dd | 200:1400 | 1083 | 16379 | 4278 | 1 (defect 19) |
| Actions 49139039451 | 6f02d06 | 10000:50000 | 35438 | 536155 | 134206 | 11 (defects 21, 22) |
| Actions 49141172888 | 1852774 | 10000:50000 | 35438 | 536155 | 133898 | 0 |

The generator grew between runs, so the local rows are not the same crates. The two Actions
rows are the same 40000 seeds; the 11 wrong answers of the first (8 `clone`, 2 `count`, 1 `go`)
all pass after 21 and 22, rerun one seed at a time. Run 49141172888
also passes fmt, clippy, `cargo test`, and `edges.py`/`callers.py --check` on tokio, serde,
ripgrep, axum and syn (stateless without check).

## Defects

Every test runs with `cargo test --locked --test edges <name>`. The failure output is at the
test-only commit; at the fix commit the test passes. "fuzz" names the seed that found it.

| # | Defect (wrong certain answer) | Test | Fix | Found by |
| --- | --- | --- | --- | --- |
| 1 | a raw pointer read as a reference: `p.is_null()` on `*const A` taken as `A::is_null` | e8bad6e | 62c6380 | review |
| 2 | `v[a..b]` read as an element, so `.len()` is the element's | e07beaa | 2be58e2 | review |
| 3 | a bound of the definition's generic parameter taken for the caller's type | 4101cc0 | 28fd5e1 | review |
| 4 | an inherent method taken before a trait method found at an earlier autoref step | 6800fd7 | 7cd78ba | review |
| 5 | `impl C<u8>` taken for every `C<T>` | 9bac0cd | 32257be | review |
| 6 | a repository method taken before a standard one of an earlier step (`into`) | 9d0408e, 0bb6624 | ae680e5 | review |
| 7 | a bound method taken while a supertrait or a standard trait has the name | d11ccc1 | adf0c88 | review |
| 8 | a method taken before one of a blanket impl of the repository (`impl<T> Tr for T`) | b89a9df | 8a8d148, ded0a25 | review |
| 9 | `Box<J>.next()` taken as `J::next` while `Box<J>: Iterator` comes first | 7c41dfe | 954d68c | review |
| 10 | a trait method taken where its trait is not in scope | 535b23d | 4dab488 | review |
| 11 | a name that a macro statement binds (`mk!(x)`) taken for an item | 7df5481 | cc4a572 | review |
| 12 | an argument beside an item of the macro (`beside!(free())`) read as code of the call | 528fb6b | 49aacab | review |
| 13 | a repository macro named like a standard one (`assert!`) read as the standard one | 1586eda | 74b6f8c | review |
| 14 | an inherent method taken before the default method of a trait impl (`impl Tr for A {}`) | f139163, f1fb7ba | 01f4775 | fuzz 20 |
| 15 | an inherent method of `J` taken on `&mut J` before `Iterator` for `&mut J` | c90f435 | 5dcd0d3 | fuzz 19 |
| 16 | `Tr::get(&self)` of `impl Tr for &A` taken on `A` (it needs `&&A`) | b53a38c | 340f5eb | fuzz 74 |
| 17 | a name taken past an item that a macro statement declares in the block | 442b35f | 7e3d545, e34a626 | fuzz 91, 93 |
| 18 | `Tr::count` of `impl Tr for &J` taken on `J` before `Iterator::count` by value | 907f3c0 | 229d8dd | fuzz 138 |
| 19 | `h.clone()` taken as `H` while `H` is not `Clone` and clones its `Deref` target | 68ac2cd | 4290b72 | fuzz 422 |
| 20 | a macro statement with attributes recorded outside its block: facts rejected, whole run failed (a regression of 17, found by the scoring) | af7d496 | 3f6072b | scoring |
| 21 | `self` without the references of `&self` or of `impl for &T` | 74b0943 | 86db29b | fuzz 13458, 30887 (Actions) |
| 22 | `Box<K>.clone()` taken as a box while `K` is not `Clone` and has `K::clone` | 17682ab | 1852774 | fuzz 23551 (Actions) |

Failure outputs at the test-only commits (thread ids removed):

```
1  a_raw_pointer_is_no_reference
   left: ["k::A::is_null", "k::A::is_null", "k::A::is_null"]   right: ["external", "external", "k::A::is_null"]
2  an_index_that_may_be_a_range_gives_no_element
   left: ["k::A::len" x10]   right: ["unknown: method call" x4, "k::A::len" x6]
3  a_generic_parameter_of_a_definition_is_not_the_callers
   left: ["dispatch k::Tr::m" x5]   right: ["unknown: method call" x3, "dispatch k::Tr::m" x2]
4  a_trait_method_with_another_self_may_come_before_the_inherent_one
   left: ["k::A::m"]   right: ["unknown: several definitions"]
5  an_impl_for_some_arguments_of_a_type_does_not_speak_for_the_others
   left: ["k::C::m"]   right: ["unknown: several definitions"]
6  a_method_of_the_standard_library_may_come_before_one_of_the_repository (into)
   left: ["k::A::into"]   right: ["unknown: method call"]
7  a_bound_has_the_methods_of_its_supertraits_and_of_the_standard_library
   left: ["dispatch k::Sub::m"]   right: ["unknown: method call"]
8  a_blanket_impl_of_the_repository_may_come_first
   left: ["k::A::go", "dispatch k::Local::go"]   right: ["unknown: method call", "unknown: method call"]
9  a_box_has_the_standard_traits_of_what_it_holds
   left: ["k::J::next"]   right: ["unknown: method call"]
10 a_trait_out_of_scope_gives_no_method
   left: ["k::t::Outer::m", "k::t::Outer::m"]   right: ["unknown: method call", "k::t::Outer::m"]
11 a_macro_statement_may_bind_the_names_that_it_is_given
   left: ["unknown: macro arguments", "k::free"]   right: ["unknown: macro arguments", "unknown: generic parameter or local"]
12 an_item_of_a_macro_statement_is_in_the_block_of_the_call
   left: ["k::free", "k::free", "k::free"]   right: ["unknown: macro arguments", "k::free", "k::free"]
13 a_macro_of_the_repository_named_like_a_standard_one_is_not_read_as_it
   left: ["k::free", "k::free"]   right: ["unknown: macro arguments", "k::free"]
14 a_default_method_of_a_trait_impl_is_a_method_of_the_type
   left: ["k::A::go"]   right: ["unknown: several definitions"]
15 a_reference_has_the_standard_traits_of_what_it_points_to
   left: ["k::J::count", "k::J::count"]   right: ["unknown: method call", "k::J::count"]
16 an_impl_for_a_reference_is_not_one_for_the_type
   left: ["k::Tr::get"]   right: ["unknown: several definitions"]
17 an_item_of_a_macro_statement_is_in_the_whole_block
   left: ["k::m::lone" x4]   right: ["k::m::lone", "unknown: macro in scope" x2, "k::m::lone"]
18 a_standard_method_by_value_comes_before_one_of_an_impl_for_a_reference
   left: ["k::Tr::count"]   right: ["unknown: method call"]
19 a_clone_of_a_type_that_is_not_clone_is_one_of_its_deref_target
   left: ["k::H::m", "k::H::m"]   right: ["unknown: method call", "unknown: method call"]
20 a_macro_statement_with_attributes_is_one_of_the_block
   Err: InvalidData "facts index out of range"
21 self_has_the_references_of_its_parameter
   left: ["k::J::count"]   right: ["unknown: method call"]
22 a_clone_of_a_box_may_be_one_of_a_method_of_what_it_holds
   left: ["k::K::m"]   right: ["unknown: method call"]
```

The order of the expected list of 17 was fixed in its fix commit (the outcomes are the same).

Why each fix is complete, in short:

- 7: a bound method is certain only if exactly one trait among the bounds and their
  repository supertraits has the name, and no standard bound or `std` method of that name may
  apply.
- 8: impls whose self type is not a repository definition are indexed by method name and
  looseness (any type, references, pointers, `Fn` types); a match makes the call unknown
  unless the blanket needs `Fn` or a repository trait the type has no impl of.
- 14, 16, 18, 21: the receiver kind of a method is computed once (`through`, `receiver`):
  how an impl for `&T` takes `T`, and the default methods of a trait impl. The by-value,
  `&`, `&mut` comparisons with standard methods use it.
- 17, 20: blocks record every statement macro call by name; a repository macro whose rules
  may declare the name (an item name at the top of a transcriber, or one from a fragment or
  an import) hides the name in the whole block.
- 19, 22: a `clone` keeps the receiver type only if the type has no `Deref` impl and no
  repository method `clone`.

## Precision and recall

`bench/compare/edges.py` and `callers.py` against SCIP. Before: `origin/main` 9293191;
after: 1852774.

| repo | precision | recall (edges) | functions recall | callers covered |
| --- | --- | --- | --- | --- |
| tokio | 0.9998 → 0.9998 | 0.5044 → 0.5025 | 0.5076 → 0.5028 | 597 → 587 |
| serde | 1.0 → 1.0 | 0.3162 → 0.3162 | 0.3785 → 0.3785 | 229 → 229 |
| ripgrep | 1.0 → 1.0 | 0.8401 → 0.8389 | 0.9144 → 0.9119 | 917 → 913 |
| axum | 1.0 → 1.0 | 0.6699 → 0.6682 | 0.6867 → 0.6822 | 573 → 571 |
| syn | 0.9998 → 0.9998 | 0.3051 → 0.3042 | 0.6684 → 0.6646 | 288 → 283 |

`edges.py --check` passes. The callers baseline is lowered in 9cc610f for tokio, ripgrep,
axum and syn: calls that rustc may send to a supertrait, standard, blanket or default method,
or to an item of a macro statement, are now unknown. No covered call is refuted.

### Disagreements

The 8 resolved sites that disagree with SCIP, at the same places before and after, are
faults of the reference:

- tokio `runtime/driver.rs:232` `IoStack`, `runtime/task/mod.rs:646` `SpawnLocation`: the
  site is in the braces of a `cfg` macro, and names the item of the same braces; SCIP, under
  all features, names the twin of the other `cfg`.
- tokio `runtime/io/registration_set.rs:207`, `scheduled_io.rs:692` `super::super::driver`:
  in `mod loom_tests`, so `super::super` is `runtime::io` and the answer `io/driver.rs` is
  right.
- tokio `scheduler/current_thread/mod.rs:621` `CurrentThread`: a `use
  scheduler::Context::CurrentThread;` in the block names the variant.
- tokio `tests/fs_uring_statx.rs:168` `write`: imported from `tokio::fs`; SCIP says `write!`.
- syn `tests/test_round_trip.rs:66`, `test_unparenthesize.rs:34` `test`: a local `fn test`;
  SCIP says the `#[test]` attribute.

## Limits that remain

- A macro statement of another crate is taken to declare no item in its block
  (`thread_local!` does).
- A blanket impl whose bound a type meets through a derive of a repository macro is not
  seen as applying.
- Ref-loose rows keep some bound lookups unknown that rustc resolves (recall, not
  soundness).
- Only the shapes the fuzzer generates are covered by it: no generic methods, no associated
  types in receivers, no trait objects.
