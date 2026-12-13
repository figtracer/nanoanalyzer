# Benchmarking

The scorers measure correctness and cost against frozen answers. Run them before and after a
change that can affect `item-diff`, `defs` or `refs`, and commit the new baseline with the
change when the scores move on purpose.

| Scorer | Measures | Truth |
| --- | --- | --- |
| `bench/itemdiff/score.py` | `item-diff` on 35 commits of reth and stateless: precision, recall, op and change-type accuracy, diff cost | `bench/itemdiff/truth/<repo>-<sha>.tsv`, reviewed by hand |
| `bench/queries/score.py` | `defs` hit@1 and hit@any, `refs` precision and recall, on 80 identifiers | `bench/queries/truth/<repo>.json`, frozen rust-analyzer answers |
| `bench/swarm/score.py` | `swarm` on 928 pairs of reth PRs that were open at the same time: share of `git merge-tree` `.rs` conflicts flagged, false alarms | `bench/swarm/truth.tsv`, from `git merge-tree` (`bench/swarm/truth.py --check` rebuilds it) |
| `bench/queries/holdout/score.py` | `defs` hit@1 and hit@any on 45 use sites kept apart from the tuning sample | `bench/queries/holdout/<repo>.tsv`, resolved by hand |
| `bench/compare/score.py` | `item-diff` on 220 commits of 5 held-out repositories, reth and stateless: precision, recall, op, change types, cosmetic edits | `bench/compare/truth.json.gz`, from the syn oracle in `bench/compare/oracle/` (`oracle.py`) |
| `bench/compare/queries.py` | `defs` recall, precision and hit@1, `refs` of one function, on a held-out repository; no baseline | a rust-analyzer SCIP index built on Actions |
| `bench/compare/edges.py` | resolved edges on a held-out repository: precision of the resolved sites (at least 99.5%), recall, unknown rate by reason; `--check` against `edges-baseline.json` | a rust-analyzer SCIP index built on Actions |
| `bench/compare/callers.py` | `callers` beside `sem find --callers` on 100 functions of a repository: caller precision, site recall, silent misses; `--check` against `callers-baseline.json` | the same SCIP index |

All are Python 3 with the standard library only. They read `--format json` output (see
[commands](cli.md#json-output)), never the text output.

## Running

Build the release binary, then give the scorers local clones of the two repositories. The
scorers only read the clones through `git`, so any clone with the commits works.

```sh
cargo build --release --locked
python3 bench/itemdiff/score.py --reth ../reth --stateless ../stateless --check
python3 bench/queries/score.py --reth ../reth --stateless ../stateless --check
```

`--bin PATH` selects another binary; the default is `target/release/nanoanalyzer`. A
repository without a path is skipped, and `--check` then compares only the commits or
identifiers that ran. `-q` prints the totals only.

For item-diff, `--check` exits 1 if any commit differs from `baseline.json`: a false
positive, false negative or entry with a wrong op or change types that is new or gone, a
changed count, or a changed cost counter. The baseline lists those entries for each commit,
so a one-item loss fails, and so does an improvement. `bench/itemdiff/test_score.py` tests
this. For queries, `--check` exits 1 if any hit rate, or the refs precision or recall, drops
by more than 0.005, or if any cost counter changes.
`--update` writes the current results to `baseline.json`. If a change moves a counter or a
score on purpose, run `--update` and commit the baseline with the change. Say in the commit
message which numbers moved and why.

The item-diff run over all 35 commits takes about 65 s of CPU on one core, most of it to index
the parent of each reth commit (3.4 min of wall time on a loaded Mac, 2026-12-12). The query run
takes about 1 minute on reth.

## Synthetic edits

`tests/synth_edits.rs` runs with `cargo test`. It applies one edit at a time to small reth and
stateless files (`tests/data/synth/`) and to this crate's sources. Edits that keep the meaning
(whitespace, comments, rustfmt layouts, trailing commas, item order) must give no change; edits
that change it must give exactly the right item and part. The default run checks 4 sites per
kind of edit and seed, in about 9 s in a debug build. `SYNTH_SAMPLES=40` checks about 1,300
cases in a minute.

## item-diff truth

`bench/itemdiff/commits.tsv` lists the commits: repository, full sha, and a note. Each commit
is diffed against its first parent. The truth file of a commit has one line per expected
entry, tab-separated:

```text
op	file	kind	name	changes
~	crates/net/network/src/peers.rs	struct	PeersManager	attrs
+	crates/tries/src/lib.rs	toplevel	#![no_std]	-
R	crates/tries/src/default.rs	file	crates/stateless/src/trie.rs	-
```

- `op` is `+`, `-`, `~`, `>` for an item moved from another file (listed under the new file
  only), or `R` for a file pair (renamed or moved with edits).
- `file` is the path in the new revision; for a removed file, the old path. Items of a renamed
  file are under the new path.
- `kind` is the item kind as `item-diff` names it, `toplevel` for file-level code, or `file`
  for a file pair.
- `name` is the qualified name, the `toplevel` label, or for `R` the old path. Whitespace does
  not count when names are compared.
- `changes` is a comma-separated subset of `signature`, `body`, `attrs` for `~`, of
  `signature`, `attrs` for `>` (`-` if neither changed), else `-`.

Lines that start with `#` are comments. Every judgment call has a comment above its lines
that says why. `use` edges are not scored.

The scorer matches entries by `(file, kind, name)` as a multiset, so two `#[cfg]` variants of
one function are two entries. It reports:

- precision: matched entries divided by reported entries;
- recall: matched entries divided by truth entries;
- op accuracy: matched entries with the same `op`;
- change-type accuracy: matched `~` and `>` entries with the same `changes`.

For each commit it also prints the false positives (FP), false negatives (FN) and matched
entries with a wrong op or change types.

The truth says what is correct, not what `item-diff` prints. Most files started from an
ast-grep cross-check, then got hand corrections. Every entry where the tool and the truth
disagreed was reviewed, and the decision is in a comment.

### Adding a commit

1. Add a line to `commits.tsv`.
2. Run `item-diff --format json <sha>^ <sha>` and write `truth/<repo>-<sha10>.tsv` from it.
3. Read the diff of the commit. Correct every line that is wrong, add the entries that the
   tool missed, and add a comment for each judgment.
4. Run `score.py --update` and commit the truth file, `commits.tsv` and `baseline.json`
   together.

Prefer commits that exercise a behavior the set does not cover yet. The set has no commit
where an impl changes its generic parameters.

## Query truth

`bench/queries/truth/<repo>.json` holds rust-analyzer's answers for the identifiers in
`sample-<repo>.tsv`, at one pinned revision per repository (stateless `b7c1466`, reth
`808f8352dd`). Each identifier has:

- `defs`: rust-analyzer's definition sites `[path, line]`. A `defs` hit matches when the path
  is the same and rust-analyzer's line is 0 to 2 lines after the hit's line.
- `from_file`: a file that uses the identifier, in another file than the definition if one
  exists. The scorer passes it to `defs --from`.
- `qualified`: `Type::name` for a method, or `null`. The scorer also runs `defs Type::name`.
- `refs_count` and `refs_lines`: rust-analyzer's references at line granularity, the
  definition included.

`refs_lines` is exact when its size equals `refs_count`. For the other identifiers, the
rust-analyzer index that produced the truth is gone, and only the count was kept. For those,
`refs_lines` is nanoanalyzer's answer at freeze time, which then contained every
rust-analyzer reference. The scorer counts their matches as `refs_count` minus the frozen lines
that the answer no longer has, so their scores are lower bounds. They are exact while the
answer still has all frozen lines. Regenerate the truth to make them exact.

For stateless, `indexed_files` lists the files that rust-analyzer indexed, and the scorer drops
answers in other files. For reth the list was not kept, so lines in files that rust-analyzer
skipped (`examples/`, `docs/`, `testing/`) count as false.

The scorer derives the revision once in a private store, records the counters of that
derivation, and runs the queries warm.

### Adding an identifier or regenerating the truth

`bench/queries/regen_truth.py` builds a truth file from a rust-analyzer SCIP index, with
exact references for every identifier. Never run it on a development laptop: rust-analyzer
took 8 minutes and 10 GB of memory on reth. Run it on a cloud machine:

```sh
git -C reth worktree add ../reth-at 808f8352dd817d6f7ed9b5479f178477c5f16375
python3 bench/queries/regen_truth.py --repo reth --checkout ../reth-at \
  --sample bench/queries/sample-reth.tsv --out bench/queries/truth/reth.json
```

Add the identifier to `sample-<repo>.tsv` first. The third column is a suffix of the
rust-analyzer SCIP symbol that selects exactly one symbol. Then run `score.py --update` and
commit the sample, the truth and the baseline together.

### Holdout

The ranking rules of `defs` were tuned on the 80 sample identifiers, so the sample alone can
overstate them. `bench/queries/holdout/` holds 30 use sites of reth and 15 of stateless that
no rule was tuned on: an identifier used in a file, and the definition it names. `draw.py`
drew them with a fixed seed (the command is in the head of each truth file). Each use was then
resolved by hand from the file's imports and the code, and the reasoning is on its line.
Draws that name a local, a parameter, a generic or an external item were skipped; they are
listed with the reason in the head of the file.

```sh
python3 bench/queries/holdout/score.py --reth ../reth --stateless ../stateless --check
```

The scorer runs `defs NAME --from FILE` and plain `defs NAME` for each use site, with the
match rule of `score.py`. `--check` and `--update` work as in `score.py`, against
`holdout/baseline.json`. Do not tune a rule on the holdout. If a change is tuned on it, draw
a new holdout with another seed.

## Measurement rules

- Score correctness against frozen truth only. Do not compare against a live run of another
  tool, which changes with its version and configuration.
- Measure cost with the counters: blobs parsed, nodes built and reused, nodes and outlines read.
  They are deterministic, so a change in a counter is a real change in work. They are the
  primary cost metric.
- Measure wall time only on a quiet machine. Record the load (`uptime`) before and after.
  Report medians of at least 3 runs, and alternate the order of the variants (A B A B), so
  that drift and thermal throttling hit both.
- On macOS, drop the first run of a freshly linked binary. The first launch can wait 10 to
  20 s in dyld.
- Give every run its own store (`NANOANALYZER_STORE`) and cache directories. A shared store
  makes the counters depend on what ran before. The scorers use a new temporary store per
  commit and per repository.
- Run heavy work on a cloud machine, not on a development laptop: rust-analyzer, truth
  regeneration, timing sweeps, and anything above about 15 minutes of CPU.

## swarm truth

`bench/swarm/collect.py` built `pairs.tsv` once from `prs.tsv`, the 1566 reth PRs merged from
June to November 2026. Two PRs pair when they were open at the same time and both change
`.rs` files. The PR that landed first is taken at its head; the other at the last commit
before it merged main past the first one, since after that merge its head already holds the
first PR. Both are replayed onto the later of their merge bases with `git merge-tree` and
`git commit-tree` with fixed dates, so the replayed commits have the same ids everywhere.
`truth.py` merges each pair with `git merge-tree --write-tree --merge-base=<base>` and lists
the conflicted `.rs` files. It needs a clone of reth with the PR heads:

```sh
git clone --bare https://github.com/paradigmxyz/reth.git reth.git
git -C reth.git fetch origin $(cut -f1,2 bench/swarm/pairs.tsv | grep -v '^#' | tr '\t' '\n' \
    | sort -u | sed 's|.*|+refs/pull/&/head:refs/pr/&|')
python3 bench/swarm/truth.py --reth reth.git --check
python3 bench/swarm/score.py --reth reth.git --check
python3 bench/swarm/speed.py --reth reth.git
```

`score.py --check` compares the counts and the classes flagged for each pair with
`baseline.json`. The run takes about 4 minutes of CPU. `speed.py` times 40 branches against
one main commit, cold and then warm.

## Scale and speed runs

These run on GitHub Actions, not on a laptop: they clone large repositories. Each command runs
under `timeout -s KILL`. Results are in [results](results.md).

```sh
python3 bench/scale/scale.py --bin BIN --repo DIR --name reth --history 2000 --diff v1.0.0..HEAD
python3 bench/engine-speed/speed.py --na BIN --engine BIN --repo DIR --name reth --work DIR \
    --runs 5 --diff HEAD~1..HEAD --ident BlockNumber
python3 bench/engine-speed/swarm.py --na BIN --engine BIN --repo DIR --name reth --rev REV \
    --agents 1 --agents 8 --agents 32 --ident BlockNumber --work DIR --save-store DIR
```

`scale.py` prints counters per step and the store size by record kind. `speed.py` compares
cold and warm medians with a similar engine. `swarm.py` runs N agents on N commits; with
`--reuse-store` it checks that a copied store parses nothing and gives the same output.
