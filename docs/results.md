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

### Resolved edges

Every site (a path, a method call or an operator) that nanoanalyzer resolves, against the
rust-analyzer SCIP occurrence at the same line and column (`bench/compare/edges.py`). Two
rows per repository: the default, and `--macros`, which expands the calls of the
repository's `macro_rules!` where the macro is certain ([proof](proofs/na-macros.md)).
`--macros` resolves more, and costs 1.5 to 7 times the cold time and 1.2 to 2.2 times the
store: it stays opt-in until that cost is within the speed bar. Linux run 49237266916
(24674f2), `--check` against `edges-baseline.json` and `edges-baseline-macros.json`; the
default output equals main's (0c71c4d) on every repository. Cold is `callers` on an empty
store, the median of 5 runs, with main built in the same job; main's cold, store and peak
RSS equal the default's within 0.01 s, 0.1% and 0.4 MB. syn's 85 more disagreements with
`--macros` are functions that a macro writes with a struct's name, which SCIP does not define.

| Repository | Mode | Sites scored | Resolved | Disagree | Precision | Recall | Recall, functions | Unknown | Cold `callers` | Store | Cold peak RSS |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| tokio | default | 103201 | 30500 | 6 | 0.9998 | 0.504 | 0.508 | 0.372 | 0.49 s | 1.94 MB | 22.7 MB |
| tokio | `--macros` | 103201 | 31234 | 6 | 0.9998 | 0.519 | 0.517 | 0.371 | 0.90 s (1.8x) | 2.42 MB | 29.1 MB |
| serde | default | 30805 | 4340 | 0 | 1.0000 | 0.316 | 0.379 | 0.479 | 0.07 s | 0.46 MB | 9.3 MB |
| serde | `--macros` | 30805 | 6036 | 0 | 1.0000 | 0.449 | 0.471 | 0.363 | 0.29 s (4.1x) | 0.98 MB | 20.2 MB |
| ripgrep | default | 39364 | 20151 | 0 | 1.0000 | 0.840 | 0.914 | 0.178 | 0.10 s | 0.70 MB | 10.6 MB |
| ripgrep | `--macros` | 39364 | 20361 | 0 | 1.0000 | 0.853 | 0.927 | 0.164 | 0.36 s (3.6x) | 1.18 MB | 19.0 MB |
| axum | default | 32402 | 9282 | 0 | 1.0000 | 0.670 | 0.687 | 0.471 | 0.15 s | 0.68 MB | 11.2 MB |
| axum | `--macros` | 32402 | 10214 | 0 | 1.0000 | 0.742 | 0.828 | 0.400 | 0.44 s (2.9x) | 1.33 MB | 18.4 MB |
| syn | default | 51185 | 12066 | 2 | 0.9998 | 0.305 | 0.668 | 0.512 | 0.20 s | 0.86 MB | 11.9 MB |
| syn | `--macros` | 51185 | 24928 | 87 | 0.9965 | 0.662 | 0.789 | 0.244 | 1.37 s (6.9x) | 1.93 MB | 25.1 MB |
| stateless | default | 7661 | 2065 | 0 | 1.0000 | 0.804 | 0.786 | 0.264 | 0.02 s | 0.13 MB | 6.4 MB |
| stateless | `--macros` | 7661 | 2042 | 0 | 1.0000 | 0.810 | 0.760 | 0.257 | 0.03 s | 0.18 MB | 7.2 MB |

On the five held-out repositories 76331 of 76339 resolved sites agree (99.990%; before:
54855 of 54862). In the 8 that disagree the reference is the one that is off: 6 are in code
that a `cfg` disables or that names the `write!` macro for a function, and 2 are a call of a
local `fn test` that it names as the `#[test]` attribute
([proof](proofs/na-recall.md#disagreements)). No site that nanoanalyzer answers `external` is
an item of the repository. Recall is the share of SCIP's references to items of the
repository that are resolved; the rest are `unknown` with a reason, never a guess. The
unknown rate is over all scored sites, and it counts sites that name other crates. An
operator is now a site, always unknown: without them the unknown rates are 1 to 2.5 points
lower.

`callers` beside `sem find --callers`, on 100 functions per repository drawn with a fixed
seed (`bench/compare/callers.py`, `--check` against `callers-baseline.json`). nano (before)
/ sem 0.30.1:

| Repository | Truth sites | Site recall | Silent misses | Certain callers that hold a truth site | nano callers refuted | Sites listed as undecided |
| --- | --- | --- | --- | --- | --- | --- |
| tokio | 742 | 0.805 (0.691) / 0.770 | 5 (11) / 1 | 454/499 / 427/532 | 0 | 9252 / 29211 |
| serde | 462 | 0.496 (0.377) / 0.636 | 6 (14) / 0 | 129/129 / 184/184 | 0 | 1017 / 2060 |
| ripgrep | 1015 | 0.903 (0.267) / 0.461 | 1 (6) / 1 | 342/342 / 371/374 | 0 | 1131 / 18611 |
| axum | 749 | 0.765 (0.196) / 0.947 | 4 (19) / 0 | 397/398 / 509/517 | 0 | 4032 / 14552 |
| syn | 409 | 0.704 (0.359) / 0.809 | 0 (21) / 16 | 189/192 / 232/238 | 0 | 12324 / 18793 |
| total | 3377 | 0.771 (0.371) / 0.70 | 16 (71) / 18 | 1511/1560 / 1723/1845 | 0 | 27756 / 83227 |

nanoanalyzer now covers 77% of the truth sites (2604 of 3377) against 70% for sem 0.30.1,
with 16 silent misses against 18. sem 0.30.1 still finds more on serde, axum and syn:
modules that a macro builds, and methods on a receiver whose type the syntax does not give.
96.9% of nanoanalyzer's certain callers hold a truth site, and none of the other 49 is
refuted: SCIP has no occurrence at their calls (45 of them are in tokio). The two columns are not the same test. nanoanalyzer gives the line and column of
each call, and a site counts only on its line. sem gives the caller entity, and a site
counts anywhere in the entity's lines. A silent miss is a truth site that is neither covered
nor listed as undecided. The 16 that remain are 7 `use` leaves on their own line, 4 uses of
a local that is named like the function, 2 names in the tokens of a macro, 2 paths to a
trait's function where an impl's function is the truth (`map(IntoResponse::into_response)`)
and 1 `.await`. The sem columns are from run 49114362707;
`sem find <name> --callers` exits 1 when the name has several definitions; `sem find
<name>@<line> --in <file> --callers` picks one.

Speed and store, GitHub Actions `ubuntu-latest`, run 49128423659, one run each (wall time is
supporting data; the counters are exact). Facts before are from run 49112855594:

| Repository | `.rs` blobs | Cold `callers` | Warm `callers` | Facts records (before) |
| --- | --- | --- | --- | --- |
| tokio | 815 | 0.44 s, 18 MB | 0.05 s | 1.85 MB (1.48) |
| serde | 207 | 0.08 s, 9 MB | 0.01 s | 0.45 MB (0.37) |
| ripgrep | 105 | 0.15 s, 12 MB | 0.01 s | 0.65 MB (0.48) |
| axum | 310 | 0.15 s, 10 MB | 0.02 s | 0.65 MB (0.53) |
| syn | 133 | 0.11 s, 14 MB | 0.02 s | 0.85 MB (0.72) |
| stateless | 49 | 0.02 s, 5 MB | under 0.01 s | 0.13 MB (0.10) |
| reth (bf41f74) | 1437 | 1.18 s, 55 MB | 0.12 s, 54 MB | 8.33 MB (7.03) |

Cold is from an empty store: every blob parsed, in 4 processes. Warm reads every facts record
and resolves the sites of the name. The facts grow by 18% on reth (8331291 bytes against
7.03 MB): the rows of types and expressions, the rules of macros, and the operator sites. A
warm `callers` on reth reads 1437 records and 780 git objects, as before. On reth, `edges`
gives 571531 sites in 2.19 s: 173637 resolved (before: 153751), 1272 dispatches, 182083
external, 14093 crate names, 200446 unknown (before: 218140). 91392 of the unknown are
method calls (before: 125699) and 12577 are operators, which were not sites before. reth is
not scored against SCIP.

On reth (local, 76bed73), over 30 first-parent steps (121 commits), `callers` at each step writes 11.5 facts
records and 124 KB on average, about 31 KB per commit; `index` over the same steps writes
5.9 MB per step. Facts are written only when an edge command runs. After an edit to one
function body, `callers` parses and writes one facts record and no other record
(`a_body_edit_rebuilds_exactly_one_facts_record`).

### Method

- Machine: Apple Silicon, macOS 26.5. Oracles: syn 2 (`bench/compare/oracle/`, no code
  shared with either tool) and rust-analyzer 1.100.1 SCIP indexes built on GitHub Actions
  (run 49090759674) at the revisions in `bench/compare/repos.tsv`.
- Commits: 35 per held-out repository, 25 reth, 20 stateless, drawn with a fixed seed from
  first-parent commits since 2024 that change 1 to 25 `.rs` files.
- item-diff: `python3 bench/compare/score.py --repos DIR [--sem BIN] --check`; the truth is
  `truth.json.gz`, rebuilt byte for byte by `oracle.py`.
- defs and refs: `python3 bench/compare/queries.py --repo DIR --scip FILE [--sem BIN]`.
- Resolved edges: nanoanalyzer at ec7b4b2. `python3 bench/compare/edges.py --repo DIR --scip
  FILE --name NAME --check`, and `python3 bench/compare/callers.py --repo DIR --scip FILE
  --name NAME --check [--sem BIN]` on a copy of the clone.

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

## Other engines

| Repository | Engine | Targets answered / 100 | Caller recall by site | Precision by caller |
| --- | --- | ---: | ---: | ---: |
| tokio | nanoanalyzer | 97 | 589/742 (0.794) | 446/491 (0.908) |
| tokio | code-graph-mcp | 90 | 309/742 (0.416) | 275/337 (0.816) |
| tokio | codebase-memory-mcp | 94 | 565/742 (0.761) | 434/626 (0.693) |
| axum | nanoanalyzer | 97 | 571/749 (0.762) | 395/396 (0.997) |
| axum | code-graph-mcp | 92 | 182/749 (0.243) | 136/148 (0.919) |
| axum | codebase-memory-mcp | 82 | 203/749 (0.271) | 155/224 (0.692) |
| ripgrep | nanoanalyzer | 100 | 914/1015 (0.900) | 340/340 (1.000) |
| ripgrep | code-graph-mcp | 98 | 312/1015 (0.307) | 229/230 (0.996) |
| ripgrep | codebase-memory-mcp | 99 | 334/1015 (0.329) | 254/292 (0.870) |

| Repository | Engine | MCP caller recall, 2k / 8k | Callee recall, 2k / 8k | Mean tokens, 2k / 8k | Warm p50, 2k (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| tokio | nanoanalyzer | 0.567 / 0.567 | 0.678 / 0.678 | 1697 / 5839 | 16.28 |
| tokio | code-graph-mcp | 0.577 / 0.577 | 0.628 / 0.628 | 268 / 268 | 0.34 |
| tokio | codebase-memory-mcp | 0.648 / 0.648 | 0.705 / 0.705 | 198 / 198 | 11.90 |
| axum | nanoanalyzer | 0.777 / 0.820 | 0.724 / 0.724 | 1702 / 6269 | 6.18 |
| axum | code-graph-mcp | 0.641 / 0.668 | 0.524 / 0.524 | 328 / 493 | 0.20 |
| axum | codebase-memory-mcp | 0.588 / 0.588 | 0.867 / 0.867 | 198 / 198 | 11.02 |
| ripgrep | nanoanalyzer | 0.853 / 0.853 | 0.996 / 0.996 | 1784 / 6376 | 6.74 |
| ripgrep | code-graph-mcp | 0.839 / 0.839 | 0.691 / 0.691 | 296 / 296 | 0.41 |
| ripgrep | codebase-memory-mcp | 0.750 / 0.750 | 0.680 / 0.680 | 204 / 204 | 11.65 |

| Repository | Engine | Mutants with a hit | Failures in affected files | Rust files per mutant |
| --- | --- | ---: | ---: | ---: |
| axum | nanoanalyzer | 6/6 | 870/870 (100.0%) | 296.8 |
| axum | code-graph-mcp | 6/6 | 870/870 (100.0%) | 244.0 |
| axum | codebase-memory-mcp | 6/6 | 86/870 (9.9%) | 3.2 |
| ripgrep | nanoanalyzer | 17/21 | 1728/2509 (68.9%) | 74.1 |
| ripgrep | code-graph-mcp | 21/21 | 2509/2509 (100.0%) | 90.2 |
| ripgrep | codebase-memory-mcp | 15/21 | 635/2509 (25.3%) | 5.5 |

On 300 functions, nanoanalyzer covered 2,074 of 2,506 reference sites (82.8%).
code-graph-mcp covered 803 (32.0%) and codebase-memory-mcp covered 1,102 (44.0%).
code-graph-mcp had the lowest warm latency on all three repositories.
On tokio, codebase-memory-mcp returned the largest share of both callers and
callees in the MCP sample.

Run 49235329529 at 4679d17, Linux, tokio 33148bd, axum 7b4c83c and ripgrep 3e85c6c.
Each engine got the same 100 targets per repository. Recall is the share of SCIP
reference lines covered after excluding lines that start a `use` item. Precision
is the share of returned callers that cover at least one such line.
nanoanalyzer reports the call line. The peers report the enclosing range, so any
truth site in it counts. A missing target earns no recall. code-graph-mcp reached
its row limit on tokio's `spawn`. The table counts the 199 callers it returned.

For MCP, each of 30 functions per repository has equal weight. The budgets are
2,000 and 8,000 tokens at four bytes per token. The tools return different content.
`context` includes tests and history, `get_ast_node` includes source and references,
and `trace_path` gives the call neighborhood alone. Missing targets score zero.
Warm latency is the median second call over three passes on the common targets,
excluding indexing and target lookup.

Impact measures file reach. Each failure counts once per mutant if the result
includes its test's source file. Each result includes the changed file. A mutant
has a hit if at least one failure counts. Tokio has no frozen mutants. These
numbers do not measure which tests would run. For example, ripgrep integration
tests launch a binary, so `tests` can select them even when `impact` never
reaches their files. See `docs/proofs/na-peers.md` for the commands and limits.

## Agents with and without nanoanalyzer

Does a coding agent do real tasks better with the MCP server than with grep, file reads and
cargo alone? Not clearly. Same agent (`codex exec`, `gpt-6-sol`, effort medium), prompt and
tools in both arms; the only difference is the server and one prompt line. 95% bootstrap
intervals over tasks; time is wall time minus waits for the machine cargo lock
([proofs and method](proofs/na-eval.md), `bench/agent-eval/`).

Localization, 25 merged reth PRs at their parent, 2 runs per arm: list the existing items
the PR must change. Truth from the syn oracle of `bench/compare/`.

| | With | Without | With − without |
| --- | --- | --- | --- |
| Recall | 0.849 | 0.817 | +0.032 [−0.000, +0.066] |
| Precision | 0.876 | 0.861 | +0.015 [−0.026, +0.056] |
| F1 | 0.840 | 0.814 | +0.026 [+0.001, +0.056] |
| Tokens | 346,159 | 225,310 | +54% [+19%, +110%] |
| Uncached tokens | 45,364 | 35,484 | +28% [+21%, +35%] |
| Time | 62 s | 55 s | +7 s [+1, +16] |
| Tool calls | 20 | 15 | +5 [+3, +8] |

Fixes, 10 merged bug fixes (9 ripgrep, 1 axum) at their parent, from the issue text, 2 runs
per arm. Success: the fix's own tests pass and no test that passed before fails.

| | With | Without | With − without |
| --- | --- | --- | --- |
| Success | 17 of 20 | 17 of 20 | 0.00 [−0.15, +0.15] |
| Tokens | 945,846 | 799,517 | +18% [−10%, +51%] |
| Time | 151 s | 130 s | +21 s [−20, +81] |
| `cargo test` runs | 4.4 | 4.1 | +0.3 [−0.4, +1.0] |

The agents called `context` 143 times, `outline` 21, `symbols` 6, `history` 2, and nothing
else; they skipped the server in 9 of 20 fix runs. No answer was wrong; 7 calls failed on
agent mistakes (a misspelled type, a line outside any item). The extra tokens are mostly the
`context` answers (median 11 KB per call). 146 runs, 64.5 million tokens.

Limits: one agent and model; PR and issue texts often name the code, so grep finds most of
it; the fix set is small and mostly old ripgrep fixes; localization tests are not scored.

## MCP and context

`context` against sem 0.30.1's context (`sem_find`, mode `context`), both over MCP, at the
same token budgets (`bench/mcp/score.py`). 30 functions per repository, truth from
rust-analyzer SCIP; mean recall per function. In parentheses: nanoanalyzer before
[na-graph](proofs/na-graph.md).

| Repository, budget | Callers nano | Callers sem | Callees nano | Callees sem | Tokens nano | Tokens sem |
| --- | --- | --- | --- | --- | --- | --- |
| axum, 2000 | **0.78** | 0.68 | 0.72 (0.59) | **0.80** | 1702 | 980 |
| axum, 8000 | **0.82** | 0.69 | 0.72 (0.59) | **0.80** | 6270 | 1368 |
| tokio, 2000 | **0.57** | 0.29 | **0.68** (0.62) | 0.33 | 1707 | 294 |
| tokio, 8000 | **0.57** | 0.29 | **0.68** (0.62) | 0.33 | 5850 | 357 |
| ripgrep, 2000 | **0.85** | 0.76 | **1.00** (0.90) | 0.97 | 1784 | 1083 |
| ripgrep, 8000 | **0.85** | 0.79 | **1.00** (0.90) | 0.97 | 6377 | 1425 |

Both found the target's source for every function, except sem for 1 tokio function it could
not find. Callees gained the calls of functions declared in the target, possible callees by
name for a call with no exact answer, and `self.f()` in a trait's default method.

Tests that fail when a function is mutated (the mutants of [impact and
tests](#impact-and-tests) whose function is not a test):

| Repository, budget | Mutants with a failing test named, nano | sem | Failing tests named, nano | sem |
| --- | --- | --- | --- | --- |
| axum, 2000 | **6 of 6** (5) | 2 of 6 | **25%** of 870 (24%) | 0.2% |
| axum, 8000 | **6 of 6** (5) | 1 of 6 | **67%** (67%) | 0.1% |
| ripgrep, 2000 | **17 of 21** (17) | 1 of 21 | **42%** of 2509 (38%) | 0.04% |
| ripgrep, 8000 | **19 of 21** (19) | 1 of 21 | **56%** (52%) | 0.04% |

Latency of a repeated call, warm store, one session, 20 functions, each called twice; ms for
the second (`bench/mcp/latency.py`), with the first call of the tool and the peak RSS of the
server. Before is the commit of [na-mcp](proofs/na-mcp.md):

| Repository | `context` p50 (before) | sem | `tests` p50 (before) | First `context` (before) | First `tests` (before) | Peak RSS MB (before) |
| --- | --- | --- | --- | --- | --- | --- |
| axum | 3.3 (25) | **0.6** | 5.8 (28) | 112 (68 to 90) | 51 (72 to 87) | 48 (43) |
| tokio | **1.2** (16) | **1.2** | 11 (139) | 205 (278) | 198 (328) | 134 (117) |
| ripgrep | 2.1 (31) | **1.2** | 2.8 (47) | 85 (18) | 44 (83 to 109) | 50 (44 to 45) |
| reth (local, 76bed73) | 12.7 (195) | | 142 (557) | 869 (978) | 833 (1141) | 405 (391) |

Latency per call in `score.py`, ms, p50 / p99: one server per budget, and each call a
function that the session has not asked before, so the walk tables are still being built:

| Repository | `callers` nano | sem | context nano (before) | sem | First call nano | sem | Server start nano | sem |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| axum | **0.17** / 18 | 6.7 / 16 | 13 (27) / 413 | **0.6** / 143 | **97** | 177 | **16** | 554 |
| tokio | **0.33** / 31 | 8.9 / 35 | 29 (92) / 1029 | **1.2** / 311 | **245** | 316 | **17** | 550 |
| ripgrep | **0.13** / 12 | 6.3 / 10 | 7.0 (35) / 348 | **1.2** / 660 | **66** | 162 | **16** | 552 |

sem answers its context from a graph in memory. `context` walks the tests' graph for each
call, over tables that a revision keeps once its walks built them: the uses of each name, a
plan of the uses to look at per unit, the reach rows per file, and the history's commits.
sem's first context of an entity in a session is its full answer; a repeat is one line, so
each budget had its own session.

`mcp` on reth (76bed73b, 1402 `.rs` files), `latency.py` at 5ad8ebb (later commits change
memory only), load 1.3:

| Tool | p50 | p99 |
| --- | --- | --- |
| `defs`, `outline` | 0.16 | 0.61 |
| `refs`, `callers`, `callees` | 0.10 to 0.39 | 2.9 |
| `context` | 13.4 | 17.5 |
| `item_diff` (`HEAD~1..3`) | 26 | 27 |
| `tests` (`HEAD~1..3`) | 144 | 144 |

At load 5 the same run gives `context` 18 ms. The reth row of the table above is the
baseline run at the final commit, load 1.3.

A warm `context` on reth expands about 21700 units and looks at about 293000 uses
(`NANOANALYZER_COUNTERS=1`: 866724 units and 11738465 uses over 40 calls); 46% of its time
is the walk, 24% the selection of tests.

Method: Apple M5 Pro, release build, load under 2.2. nanoanalyzer at
the commit of [na-graph](proofs/na-graph.md); sem 0.30.1 (macOS arm64 binary, sha256
`feeae479bbac6d6169c66d8d04d2ed89f03306fa7be8b7271e343707d76ebd75`), telemetry and update
checks off, its own home directory. Truth callers are the functions around SCIP references to
the function, `use` lines left out; truth callees are the repository functions that SCIP
references inside its range. A context holds one when it names a function of that name in
that file: sem gives no lines, so this rule is the same for both, and for nanoanalyzer a
source block that holds the line counts too. sem is asked by name and file, and once more
for the nearest candidate when the name is ambiguous. A failing test counts when the context
names it, or lists a `tests` filter that selects it. Tokens are bytes / 4 for both.
`python3 bench/mcp/score.py --repo R --scip R.scip --name R [--sem BIN] --check`.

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

## impact and tests

`tests` against real test results (`bench/impact/mutate.py`, Linux runner, run 49171461767 at
d4008a6). For each commit: the parent's and the commit's full suite (`cargo nextest run
--workspace`, 60 s per test, and the doc tests), and two mutants of functions the commit
changed (a `panic!` at the start of the body, or a number literal plus one). A failing test
counts when it fails twice on one side and passes twice on the other, and, if missed, also
when it runs alone; tests that flip otherwise are flaky and left out. Each check also records
what main's binary (b60e4c6) selects.

| Repository | Commits | Mutants | Failing tests | Missed | Flaky, left out |
| --- | --- | --- | --- | --- | --- |
| ripgrep 3e85c6c | 30 | 36 | 2519 | 0 | 160 |
| axum 7b4c83c | 16 | 29 | 884 | 0 | 0 |
| stateless b7c1466 | 12 | 19 | 39 | 0 | 0 |
| serde 0233d41 | 14 (2 do not build) | 0 | 0 | 0 | 0 |

Selection and time over the commits (history checks), main then this version:

| Repository | Tests selected | Suite time | Selected time | Time saved | `tests` time |
| --- | --- | --- | --- | --- | --- |
| ripgrep | 88.7% → 74.2% of 38743 | 239.9 s | 150.6 s → 131.3 s | 37% → 45% | 0.21 s per commit |
| axum | 100% → 93.8% of 7534 | 352.4 s | 215.8 s → 182.3 s | 39% → 48% | 0.22 s per commit |
| stateless | 73.1% → 49.3% of 432 | 722.4 s | 640.7 s → 616.3 s | 11% → 15% | 0.08 s per commit |
| serde | 92.6% → 92.6% of 5740 | 148.1 s | 38.5 s → 39.3 s | 74% → 73% | 0.13 s per commit |

On mutants: ripgrep 63.2% → 61.3%, axum 49.1% → 49.1%, stateless 28.6% → 15.4%. Selected
time is the shorter of two runs of each selection, in turns. Where precision stays low:
ripgrep's integration tests run the `rg` binary, so a change the binary reaches selects all
of them; serde's commits change crate-level attributes and manifest versions, which select
the package and its dependents; stateless's slow fixture tests are reached by most commits.
Of stateless's last 30 commits (`bench/impact/score.py`), 4 select every package (12 before),
9 whole packages, 16 tests by name and 1 nothing.

sem 0.30.1, `sem impact --diff <range> --tests`, replayed on the checks of run 49167104980,
the same commits and mutants (`bench/impact/sem.py`, local; a failing test counts as listed
when sem lists a test of its name or it is the mutated function):

| Repository | Failing tests | Listed by `tests` | Listed by sem |
| --- | --- | --- | --- |
| ripgrep | 2524 | 2522 | 114 |
| axum | 884 | 884 | 12 |
| stateless | 39 | 39 | 5 |

The 2 ripgrep tests are `ignore` walk tests that fail next to other walk tests at the parent
and pass alone; run 49171461767 leaves them out as flaky.

Speed on reth: `tests <merge base>..<head>` for 10 PR heads (`bench/impact/speed.py`, Linux
runner, run 49162595811): median 4.95 s with an empty store (6.45 s before), 3.26 s warm
(4.78 s before). A name lookup no longer hashes every name of the file that holds it.

swarm: the 62% false alarms are the textual flag (two edits of one item, container or `use`
group that git merges). `impact` does not change which pairs git merges, so the flag stays
at 465 of 755 clean pairs and 172 of 173 conflicts (run 49143555925). Confirming the
heuristic signature-use class by one step of `impact` cut it from 254 to 244 pairs and made
swarm 15 times slower; it was reverted ([proofs](proofs/na-impact.md#rejected)).

## tests --coverage

[Proofs](proofs/na-covsel.md). Run 49219512586 at 84ad82d (all jobs green),
`bench/impact/mutate.py --coverage`, per-test coverage of the suite at each commit's parent:

| Repository | Failing tests | Missed | Selected over history, without / with | On mutants | Time saved | Coverage per revision | Stored |
| --- | --- | --- | --- | --- | --- | --- | --- |
| ripgrep | 5201 | 0 | 74.5% / 64.8% | 59.0% / 26.6% | 44.2% / 48.9% | 76 s | 262 KB, 1267 tests |
| axum | 2125 | 0 | 95.9% / 90.0% | 54.5% / 44.4% | 48.7% / 49.1% | 104 s | 72 KB, 464 tests |
| stateless | 52 | 0 | 43.1% / 42.5% | 14.4% / 13.2% | 16.1% / 16.5% | 73 s | 3 KB, 32 tests |
| serde | 0 | 0 | 92.6% / 92.6% | | 72.1% / 72.4% | 24 s | 55 KB, 410 tests |

Missed is 0 also with coverage 1 to 12 commits older (199 rulings), but older coverage
almost never narrows: 1 of 199 drops a test, since the commits in between reach the tests
with changes coverage cannot rule out. sem 0.30.1 takes no coverage.

## api, history and coverage

[Proofs](proofs/na-api.md). Linux runs: truth 49198350673, api 49201520601, final 49207225984 (e002cbc, all jobs green).

`api` against cargo-semver-checks v0.52.0, 78 release pairs of 8 crates:

| Measure | `api` | cargo-semver-checks v0.52.0 |
| --- | --- | --- |
| Breaking changes found (of 209 it lists) | 118, and 19 unknown | 209 |
| Breaking changes in scope found | 118 of 130 (0.908) | |
| Majors that are breaking, per review | 119 of 119 | |
| Majors it also lists | 99 of 119 (0.832); 20 are its limits | |
| Verdict per pair agrees | 78 of 78 | |
| Time, 78 pairs, same runner | 7.81 s | 467.1 s |

Per crate (breaking / found / unknown / missed / precision): itertools 35/25/10/0/0.889,
indexmap 7/6/1/0/1.000, syn 120/48/6/66/0.958, axum 19/11/2/6/0.423, bytes 28/28/0/0/1.000;
regex, serde and anyhow have none and we say none. syn's 66 misses are items declared by
its own macros, counted as `unread`; axum's 15 extra majors are `Sync` bounds that
cargo-semver-checks has no lint for.

`history` on ripgrep, 26 functions, 51 commits that change one (git oracle):

| Tool | Found | Missed | Extra | First call | Median call |
| --- | --- | --- | --- | --- | --- |
| nanoanalyzer | 51 | 0 | 0 | 431 ms (363 with a commit-graph) | 172 ms (114) |
| sem 0.30.1 | 48 | 3 | 0 | 32 ms | 47 ms |

First `context` of a session on reth, Linux, blobless clone, warm store:

| Binary | First `context` | Warm `context` p50 | First `tests` | Peak RSS |
| --- | --- | --- | --- | --- |
| e938e2c (before) | 1144 ms | 34.2 ms | 2047 ms | 404 MB |
| this branch, no commit-graph | 802 ms | 34.0 ms | 1844 ms | 404 MB |
| this branch, `commit-graph write --reachable --changed-paths` | 229 ms | 31.3 ms | 1996 ms | 402 MB |

Run 49207225984 at e002cbc, `bench/mcp/latency.py --n 20`, reth bf41f74, load 1.7 to 2.3
(run 49205186491 before na-api-7: 1369 / 920 / 276 ms). tokio first `context` in the same
run: 500 ms, e938e2c 477 ms. The first
`context` was 826 ms before the last round (eb794b5) and 1773 ms after it (run 49196262068).

`coverage` on ripgrep (cargo llvm-cov, Linux):

| Measure | ripgrep 3e85c6c |
| --- | --- |
| `.rs` files in the report and the tree | 68 |
| Items checked (all, not a sample) | 3725, 2563 with instrumented lines |
| Items whose lines differ from the lcov lines of their span | 0 |
| Items whose lines from the llvm-cov JSON differ from the lcov | 0 |
| Per-test reports (10 grep-searcher tests, one profile each) | 44 items run; 0 differ in the tests listed |

Run 49205186491 (`bench/coverage/check.py`, baseline `bench/coverage/baseline.json`). sem
0.30.1 has no coverage command.
