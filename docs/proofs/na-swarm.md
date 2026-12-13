# Proofs: na-swarm

`nanoanalyzer swarm`: which of N branches off one base change the same code. Branch
`swarm/na-swarm` on `origin/main` 3b34156. Linux proof: workflow `.github/workflows/proof.yml`
on `proof/na-swarm-final`, run 49102896271, at 52859b6 (later commits change docs only).

## Results

| Measure | Result |
| --- | --- |
| Pairs of reth PRs open at the same time | 928 (868 sharing a base, 60 disjoint) |
| Pairs where `git merge-tree` conflicts in a `.rs` file | 173 |
| Of those, pairs `swarm` flags | 172 (99.4%) |
| Conflicted `.rs` files that a collision names | 284 of 285 (99.6%) |
| Clean pairs flagged | 465 of 755 (62%) |
| 40 branches, warm store | 0.39 s median of 7; 0 blobs parsed |
| 40 branches, empty store | 4.4 s; 1706 blobs parsed |

The miss is reth 27438 against 27436: both add tests at the end of
`crates/engine/tree/tests/e2e-testsuite/main.rs`. Only the same-file class names it, and
that class is not in the flag (it would add 66 clean pairs). The false alarms are mostly two
edits of one item or one impl whose lines are apart, so git merges them. Class details are in
[results](../results.md#swarm).

## Findings

Each was committed test-only first, then fixed. Tests are in `tests/swarm.rs`.

| id | defect | test | test-only commit | fix commit |
| --- | --- | --- | --- | --- |
| na-swarm-1 | Two branches that touch the same items gave a same-container collision for every pair of those items, on top of the same-item ones, and one semantic collision per user item | `shared_items_only_give_same_item_collisions`, `one_semantic_collision_per_changed_item_and_pair` | 5a56f41 | 8f70947 |
| na-swarm-2 | A removed file did not meet edits of its `use` lines in another branch (reth 25916 against 25002, a modify/delete conflict), and two branches adding one path with different items did not collide | `a_removed_file_meets_any_change_in_it`, `two_branches_adding_one_file_collide` | 04d0d25 | 3a25c92 |
| na-swarm-3 | A ref named twice (`agent/x` and `refs/heads/agent/x`) was two branches that collided with each other | `a_ref_named_twice_is_one_branch` | 325d5aa | f20230f |
| na-swarm-4 | After the rebase on 3b34156, container keys drop spaces (`<Bar as Tr>` keys as `<BarasTr>`). A trait method's new signature then missed a new impl of the trait in another branch: the trait was not found in the impl's container | `a_trait_method_change_meets_a_new_impl_of_the_trait` | f1ff4f9 | 14418b3 |

na-swarm-2 was found by the truth harness. The scorer also had a defect of its own: it matched
conflicts in renamed files by the branch-side path. 7d14f28 matches them by the base-side
path, as `swarm` names them.

## Reproduction

`cargo test --locked --test swarm <test> -- --exact`, at each test-only commit and at the tip.
The `repro` jobs of the proof run do this for every row above: each test fails at its
test-only commit and passes at the tip. Local output at f1ff4f9:

```
thread 'a_trait_method_change_meets_a_new_impl_of_the_trait' panicked at tests/swarm.rs:472:5:
assertion `left == right` failed
  left: []
 right: ["Semantic 0 1 Tr::m <Bar as Tr>::m"]
```

The truth and the score:

```
python3 bench/swarm/truth.py --reth <bare reth clone> --check
python3 bench/swarm/score.py --reth <bare reth clone> --check
python3 bench/swarm/speed.py --reth <bare reth clone> --runs 7
```

The `swarm` job of the proof workflow clones reth, fetches the pinned PR heads, and runs these.

## Limits

- The semantic class matches names. It is marked heuristic and is not in the flag.
- A pair is one branch against another. Three branches that conflict only together are not
  found.
- Each run diffs every branch again. A stored diff per pair of trees would make the matrix
  incremental; it needs a store record and is left out of this change.
- No `cargo check` of clean merges was run, so semantic conflicts have no truth yet.
