# Results

Release build on Apple Silicon macOS. Times include starting `git cat-file`, which is most of
the warm time.

| Repository and query | Store | Work | Time |
| --- | --- | --- | --- |
| runq (5 `.rs` files), `symbols HEAD queue` | empty | 5 blobs parsed, 6 nodes built | 18.4 ms (median of 10) |
| runq, `symbols HEAD queue` | warm | 1 node lookup | 11.9 ms (median of 10) |
| runq, `item-diff HEAD~3 HEAD` | empty | diff read 4 nodes and 2 outlines | correct: 1 added, 2 changed in `src/os.rs`; a comment-only edit not reported |
| stateless (about 50 `.rs` files), `item-diff HEAD~2 HEAD` | empty | 54 blobs parsed, 64 nodes built; diff read 24 nodes and 11 outlines | 0.08 s |
| stateless, `defs HEAD StatelessTrie` | warm | | 0.016 s |

For comparison, a bare `git rev-parse` takes about 8 ms on the same machine.

## Cost follows the change

From the test suite (`tests/index.rs`): an edit to `a/b/c/d/deep.rs` parses 1 blob, builds 5
nodes (the root, `a`, `b`, `c` and `d`) and reuses 4 side subtrees and 5 blobs. Deriving the
same revision again is one lookup. The same blob at two paths, or in two commits, is parsed once.
Two derivations from empty stores give byte-identical records and the same root digest.

## nanoanalyzer vs sem

Both tools scored against the same independent oracles with the same rules
(`bench/compare/`). nanoanalyzer at 89d626c; sem 0.30.1 (macOS arm64 binary, sha256
`feeae479bbac6d6169c66d8d04d2ed89f03306fa7be8b7271e343707d76ebd75`), run with telemetry off.

### item-diff: 220 commits, 7 repositories

| Repository | Commits | Truth | nano P | nano R | sem P | sem R |
| --- | --- | --- | --- | --- | --- | --- |
| tokio | 35 | 331 | 1.0000 | 1.0000 | 0.9258 | 0.8671 |
| serde | 35 | 51 | 1.0000 | 0.9608 | 0.7377 | 0.8824 |
| ripgrep | 35 | 179 | 1.0000 | 1.0000 | 0.8537 | 0.9777 |
| axum | 35 | 144 | 0.9931 | 1.0000 | 0.9531 | 0.8472 |
| syn | 35 | 34 | 1.0000 | 1.0000 | 0.8333 | 0.7353 |
| reth | 25 | 233 | 1.0000 | 1.0000 | 0.5730 | 0.9099 |
| stateless | 20 | 158 | 1.0000 | 1.0000 | 0.8537 | 0.8861 |
| **total** | 220 | 1130 | **0.9991** | **0.9982** | 0.7934 | 0.8903 |

| Total | nanoanalyzer | sem 0.30.1 |
| --- | --- | --- |
| right operation (added, removed, changed, moved) | 0.9973 | 0.9513 |
| right change types (signature, body, attributes) | 1.0000 | not reported |
| comment- or layout-only items reported (of 289) | 1 | 60 (48 more flagged cosmetic) |
| file-level code (258 changes) P / R | 0.9847 / 1.0000 | not reported |

nanoanalyzer scored with sem's coarser names gives the same totals. Disagreements by class:

| Class | nano | sem | Example |
| --- | --- | --- | --- |
| unchanged item reported as moved within the file | 0 | 156 | tokio 10c9eeb6 `Notified<S>::header` |
| doc or attribute change not reported on the item | 0 | 103 | tokio 7388f2d2 `UdpSocket::set_multicast_loop_v4` |
| impl reported changed because an item in it changed | 0 | 53 | tokio 0fbde0e9 `impl Semaphore` |
| changed item reported as added | 1 | 37 | tokio f26c9663 `Inner::park` |
| changed generics or lifetimes reported as removal and addition | 1 | 20 | serde 8e1ae685 `impl Display for Expected + 'a` |
| changed impl header reported as a rename | 0 | 12 | tokio 12920cea `impl FsyncFut<'fd>` |
| removed item not reported | 2 | 9 | serde 97168d3a `internals/deprecated.rs` |
| added item reported as changed or moved | 2 | 6 | serde 97168d3a `deprecated.rs` |
| item of a renamed file reported as moved | 0 | 6 | syn d257968a `tests/test_punctuated.rs` |
| move to another file reported as removal and addition | 0 | 12 | reth 0416550c `ChainStateBlockReader` |
| comment or layout change reported as a change | 0 | 6 | serde d4486be2 `enum Enum` |
| changed item not reported | 0 | 6 | reth df1157bf `EitherReader` methods |
| other | 0 | 9 | reth e3173407 items of a renamed type |

sem also lists items inside function bodies (49, not scored) and skips extern-block functions.
The only nano disagreements: serde 97168d3a, where nanoanalyzer pairs a moved file that git
does not (it is 66% the same items), and axum 9ec85d69, a method moved between two impls of
one type (documented in design.md, Limits).

### defs and refs: 5 repositories against rust-analyzer

| Repository | Definitions | defs recall nano / sem | items only nano / sem | defs precision nano / sem | hit@1 nano `--from` / nano / sem | refs P nano / sem | refs R nano / sem |
| --- | --- | --- | --- | --- | --- | --- | --- |
| tokio | 10584 | 0.907 / 0.782 | 0.923 / 0.921 | 0.955 / 0.951 | 0.417 / 0.363 / 0.327 | 0.057 / 0.010 | 0.996 / 0.567 |
| serde | 4316 | 0.880 / 0.619 | 0.870 / 0.857 | 0.992 / 0.988 | 0.580 / 0.510 / 0.370 | 0.094 / 0.013 | 0.645 / 0.128 |
| ripgrep | 5520 | 0.844 / 0.654 | 0.808 / 0.807 | 0.985 / 0.982 | 0.597 / 0.480 / 0.450 | 0.189 / 0.005 | 1.000 / 0.107 |
| axum | 3325 | 0.913 / 0.773 | 0.925 / 0.922 | 0.979 / 0.975 | 0.607 / 0.560 / 0.537 | 0.261 / 0.002 | 0.999 / 0.012 |
| syn | 5358 | 0.780 / 0.752 | 0.927 / 0.926 | 0.974 / 0.974 | 0.073 / 0.067 / 0.053 | 0.005 / 0.003 | 0.883 / 0.479 |

"Items only" leaves out fields and enum variants, which sem does not index. On no kind does
sem find a definition that nanoanalyzer misses. Both miss the same items: those in calls of
macros defined in another file (syn `ast_struct!`, tokio `cfg_rt!`, ripgrep `rgtest!`).
nanoanalyzer also misses files reached through symlinks (serde) and `extern crate`. refs
are for one function: nanoanalyzer `refs Type::name` matches by name; sem `find --callers`
gives mostly possible callers by name, field reads included, and misses calls in other
crates. syn's precision is low for both: most of its methods share a name.

### Method

- Machine: Apple Silicon, macOS 26.5. Oracles: syn 2 (`bench/compare/oracle/`, no code
  shared with either tool) and rust-analyzer 1.100.1 SCIP indexes built on GitHub Actions
  (run 49090759674) at the revisions in `bench/compare/repos.tsv`.
- Commits: 35 per held-out repository, 25 reth, 20 stateless, drawn with a fixed seed from
  first-parent commits since 2024 that change 1 to 25 `.rs` files.
- item-diff: `python3 bench/compare/score.py --repos DIR [--sem BIN] --check`; the truth is
  `truth.json.gz`, rebuilt byte for byte by `oracle.py`.
- defs and refs: `python3 bench/compare/queries.py --repo DIR --scip FILE [--sem BIN]`.

### Speed: GitHub Actions, cold and warm

Median of 5 runs, seconds, peak RSS in MB. Cold: empty caches. Warm: caches left by one run.
nanoanalyzer at c531f69, sem 0.30.1 (pinned commit, built on the runner).

| Repository, command | nano cold | sem cold | nano warm | sem warm | nano RSS | sem RSS |
| --- | --- | --- | --- | --- | --- | --- |
| reth, diff `HEAD~1..HEAD` (1 file) | 0.022 | 0.044 | 0.014 | 0.019 | 8 | 48 |
| reth, diff `HEAD~10..HEAD` (24) | 0.092 | 0.156 | 0.021 | 0.035 | 15 | 111 |
| reth, diff `HEAD~50..HEAD` (194) | 0.60 | 0.93 | 0.064 | 0.115 | 33 | 237 |
| reth, diff `v1.0.0..HEAD` (1785) | 1.79 | 5.82 | 0.36 | 3.98 | 101 | 568 |
| bevy, diff `HEAD~1..HEAD` (10) | 0.060 | 0.107 | 0.016 | 0.030 | 10 | 90 |
| bevy, diff `HEAD~10..HEAD` (61) | 0.19 | 0.29 | 0.028 | 0.053 | 13 | 114 |
| bevy, diff `HEAD~50..HEAD` (244) | 0.73 | 1.06 | 0.073 | 0.183 | 25 | 185 |
| bevy, diff `v0.14.0..v0.15.0` (1140) | 1.57 | 2.14 | 0.20 | 0.50 | 45 | 327 |
| polkadot-sdk, diff `HEAD~1..HEAD` (69) | 0.088 | 0.130 | 0.028 | 0.064 | 70 | 252 |
| polkadot-sdk, diff `HEAD~10..HEAD` (188) | 0.37 | 0.57 | 0.062 | 0.116 | 127 | 328 |
| polkadot-sdk, diff `HEAD~50..HEAD` (514) | 1.14 | 1.95 | 0.138 | 0.399 | 164 | 466 |
| polkadot-sdk, diff `HEAD~500..HEAD` (1691) | 3.15 | 6.52 | 0.35 | 2.45 | 238 | 722 |
| reth, `defs BlockNumber` / `find` | 1.14 | 4.49 | 0.011 | 0.016 | 46 | 647 |
| reth, `defs new` / `find` | 1.15 | 4.58 | 0.041 | 0.016 | 46 | 630 |
| bevy, `defs World` / `find` | 1.78 | 5.00 | 0.011 | 0.016 | 42 | 686 |
| bevy, `defs new` / `find` | 1.82 | 5.01 | 0.043 | 0.017 | 42 | 681 |
| polkadot-sdk, `defs Runtime` / `find` | 3.53 | 18.31 | 0.016 | 0.024 | 211 | 3460 |
| polkadot-sdk, `defs new` / `find` | 3.55 | 18.39 | 0.052 | 0.025 | 211 | 3405 |

The number after a range is the `.rs` files that differ. nanoanalyzer is slower in one place:
warm `defs new`, which prints 831 to 1108 definitions read from as many outlines, against
one cached answer. sem's `find --callers` exited with status 1 on every repository, so `refs`
has no sem column; nanoanalyzer `refs BlockNumber` took 1.22 s cold and 0.079 s warm on reth.

Agents on reth, each running item-diff of its commit against its parent and `defs` of one name,
on commits 5 apart: one store shared by all for nanoanalyzer, a checkout and caches per agent
for sem. Files parsed: nanoanalyzer's `blobs parsed`, sem's files opened by `find` (strace).

| Agents | Distinct `.rs` blobs | Files over all agents | nano parsed | sem opened | nano s, in turn | sem s, in turn | nano s, at once | sem s, at once |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | 1438 | 1437 | 1438 | 1440 | 1.18 | 5.06 | 1.16 | 4.97 |
| 8 | 1611 | 11435 | 1611 | 11454 | 1.80 | 39.9 | 6.94 | 31.9 |
| 32 | 2377 | 45368 | 2377 | 45435 | 4.33 | 157.6 | 27.2 | 133.0 |

nanoanalyzer's parsing follows the distinct blobs; sem's follows agents times files. Agents
started at once on an empty store parse the same files before any is stored: 32 at once take
27.2 s against 4.3 s in turn. Before parsing in several processes they took 20.4 s at once
(run 49092691874). A store copied from another runner was used by 32 agents with 0 blobs parsed and the same outputs, and
a store built on the second runner was byte-identical to it (`diff -r`).

Method: GitHub Actions `ubuntu-latest`, 4 vCPUs, 16 GB, git 2.56.1, run 49103965448. Both
tools ran on the same runner in each job; CPUs were AMD EPYC 9V45 (reth), 9V74 (bevy,
polkadot-sdk) and Intel Xeon 8573C (agents). Commands: `python3 bench/engine-speed/speed.py --na BIN --engine BIN --repo DIR
--runs 5 --diff A..B --ident NAME` and `python3 bench/engine-speed/swarm.py --agents 1
--agents 8 --agents 32 [--save-store DIR | --reuse-store DIR]`. Wall time includes process
start. Before na-scale-2 (`docs/proofs/na-scale.md`), a cold one-file diff of reth parsed
1438 files and took 2.53 s.

### Scale: one store over a history

Run 49091024967, before the fixes in `docs/proofs/na-scale.md` (they change no stored record).
`python3 bench/scale/scale.py --history N`: index N first-parent commits in order into one
store. The first three columns count the commits after the first; the last three are the
final store.

| Repository | Commits | Blobs parsed | Store written | Outlines | Nodes | Name records |
| --- | --- | --- | --- | --- | --- | --- |
| reth | 1999 | 7036 | 2.45 GB | 163 MB | 462 MB | 1.84 GB |
| bevy | 499 | 1593 | 740 MB | 41 MB | 150 MB | 568 MB |

Parsing follows the distinct blobs. Nodes and name records grow about 1.2 MB a reth commit
while outlines grow 80 KB: each changed directory stores summaries of its whole subtree. A
cold reth index wrote 19.6 MB and peaked at 46 MB RSS.

## swarm

`swarm` against `git merge-tree` on 928 pairs of reth PRs that were open at the same time
(`bench/swarm`, Linux runner, run 49102896271):

| Measure | Result |
| --- | --- |
| Pairs where git conflicts in a `.rs` file | 173 of 928 |
| Of those, pairs that `swarm` flags | 172 (99.4%) |
| Conflicted `.rs` files that a collision names | 284 of 285 (99.6%) |
| Flagged pairs that git merges cleanly | 465 of 637 (73%) |
| Clean pairs flagged | 465 of 755 (62%) |
| 40 branches, warm store | 0.39 s (median of 7); 0 blobs parsed; 896 nodes, 367 outlines, 169 blobs read |
| 40 branches, empty store | 4.4 s; 1706 blobs parsed |

A pair is flagged when it has a same-item collision, or a same-container one in an impl,
trait, inline module or `use` group. By class:

| Class | Pairs flagged | Of them with a git conflict | Recall alone |
| --- | --- | --- | --- |
| same item | 284 | 130 (46%) | 75% |
| same container | 489 | 129 (26%) | 75% |
| same use group | 214 | 99 (46%) | 57% |
| same file (not in the flag) | 242 | 83 (34%) | 48% |
| signature use (heuristic, not in the flag) | 254 | 99 (39%) | 57% |
| flag: item, container, use group | 637 | 172 (27%) | 99.4% |
| flag plus same file | 704 | 173 (25%) | 100% |

The missed pair adds test functions at the end of one file (`same file` only). Most false
alarms are two edits of one item, or of one impl, that git merges because their lines are
apart; they still change the same code, so a reviewer of the second branch should know.

No other tool we know of compares N branches against one base.

Method: the PR that landed first is taken at its head, the other at its last commit before it
merged main past the first. Both are replayed onto one base. Truth is `git merge-tree` of the
two; `swarm` runs on the same base and commits. See [benchmarking](benchmarking.md#swarm-truth).
