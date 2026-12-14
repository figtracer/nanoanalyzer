# Reuse of nanorust

The question: which parts of nanoanalyzer can be replaced by nanorust (nanocodexyz/nanorust,
measured at `990d8f3`, its `main`). The answer today: none without a loss. nanorust's lexer and
parser are 4 and 21 times faster and agree with ours on every valid file. But the parser
gives no tree for 69% of the broken files that nanoanalyzer must still index, and the other
pieces are a compiler's: one cfg, one edition, whole-file success or failure, std maps and
locks. The steps below become possible after the [requests](#requests-to-nanorust) land.

## Results

Corpus: the `.rs` files at HEAD of axum, reth, ripgrep, sem 0.30.1's source, serde, stateless,
syn and tokio (3324 files, 42.4 MB). `bench/reuse` (`cargo run --release --manifest-path
bench/reuse/Cargo.toml -- <dirs>`), release build, Apple M5 Pro, load 6 to 8, one thread.

| Measure | nanoanalyzer (ra_ap_syntax 0.0.370) | nanorust-syntax |
| --- | --- | --- |
| Lex, all files | 143 ms | **37 ms** |
| Parse (lex included), all files | 1306 ms | **63 ms** (about 680 MB/s) |
| Whole outline (parse, walk, hashes) | 2991 ms | |
| Valid files with no tree | 0 | 1 (a cargo-script frontmatter, reth `docs/cli/help.rs`) |
| Same, edition 2024 | | 3 (syn's `mod gen`, right for 2024) |
| Token streams equal, valid files | | 3324 of 3324 |
| Token streams equal, one junk token inserted (`'`, `b'`, `"`, `/*`, ...) | | 9282 of 9972 (93.1%) |
| Items per kind, valid files (fn, impl, struct, enum, trait, type, const, static, mod, use, macro_rules, union) | 98185 | 98185, equal per kind |
| Broken revisions (delete a line, cut the file, add a `{` line): files with no tree | 0; outlines keep 65% to 80% of the items, per repository | **6825 of 9882 (69.1%)** |
| Files with a `macro_rules!`: expanded | the calls it is certain of: 5209 items | 209 of 212 whole files (6953 items), for one edition and no cfg |
| Expansion time, those 212 files | 531 ms (whole outline) | 1690 ms, of which 1600 ms one 4 KB reth file (`sparse_guidance.rs`, a doubling macro) |
| Memory of the syntax tree | rowan, a node or token per heap object | struct of arrays, 9 B per token and 13 B per node; 3537586 tokens and 2575412 nodes for reth |

The token streams differ only on broken input: nanorust reads an unterminated `'` or `b'`
literal to the next quote or the end of the file, where rustc_lexer (and so ra_ap_syntax)
stops at the end of the line (575 of 690); a float before a quote (34); an unknown prefix
(`mod'`) is a keyword for nanorust and an identifier for rustc_lexer (77); 4 others. Item counts differ per file only where
the two put things in different places: nanorust lists macro calls, `extern crate` and extern
blocks as items; nanoanalyzer lists them as file-level code.

## Subsystem map

| nanoanalyzer | Lines | nanorust piece | Verdict |
| --- | --- | --- | --- |
| Parser: `ra_ap_syntax` in `outline.rs`, `facts.rs`, `marks.rs`, `api.rs`, `expand.rs` | dependency | `syntax::{lex, parse, Ast}` | **Keep.** 21 times faster and exact on valid code, but stops at the first error ([D1](#design-requests)). Moving the five tree walkers (about 11000 lines) to the postorder `Ast` is the largest win once D1 lands. |
| Nesting bound before parsing (`nesting.rs`) | 598 | `parse::DEPTH_MAX` | **Keep** while the parser is ra_ap_syntax: the bound is of ra's recursion. With nanorust's parser it goes away, since that parser stops at depth 4096 by itself. |
| Token scans (`outline::ident_tokens`, `ident_uses`) | 120 | `syntax::lex` | **Keep.** A lexer that differs on broken input from the one that built the outline would make the identifier set and the uses disagree. Swap together with the parser, after M1. |
| Outline hashes (BLAKE3, 16 bytes) and store keys | | `syntax::hash::Hasher` (128-bit multiply-fold) | **Keep.** The store is shared and content-addressed; a non-cryptographic hash lets crafted content collide and hide a change. Hashing is not a measurable share of the outline. |
| Item identity for `item-diff` (`outline.rs`) | | `syntax::identity::{items, diff}` | **Keep.** It asserts an error-free tree, does not descend into fn bodies, and keys items by header text with ordinals; nanoanalyzer's item-diff is scored against sem 0.30.1 and has rules (rustfmt reflows, cfg twins, generated items) it lacks. Its interface/body/layout split is worth copying as an idea only. |
| `macro_rules!` expander (`expand.rs`) | 2023 | `syntax::expand`, `parse::fragment_end` | **Keep** the expander; it is per call, cfg-blind and declines unless certain in all editions, while nanorust's rewrites the whole file for one edition and one cfg, fails it on one bad call, and has no step budget. **Reuse `fragment_end`** for the fragment reader once the parser is nanorust's ([step 3](#ranking)). |
| Crate layout from manifests (`layout.rs`) | 1238 | none (nanorust reads no `Cargo.toml`) | **Keep.** |
| Module tree, `#[path]` (`resolve.rs` `Laid`) | | `syntax::crate_table::build` | **Keep.** One cfg, needs every file to parse, and fails the crate on one error; we keep cfg twins and unknowns. |
| Resolver (`facts.rs`, `resolve.rs`) | 6480 | `syntax::resolve` (one expanded file), `crates/resolve` (over build records), `front::{collect, import}` | **Keep.** nanorust resolves a cfg-stripped, fully expanded crate and has no "unknown with a reason". `crates/resolve` takes a `RwLock` and std `HashMap`s on its lookup path; `front` (92000 lines) depends on the IR and backends and takes `Mutex`es and Fx `HashMap`s throughout. |
| Store (`store.rs`) | 304 | `fncache::RecordStore` (a trait for compiled code) | **Keep.** Nothing to share. |
| Impact, tests, callers | | `fncache`, `export` (`.nrx`) from a build | **Add** as an exact mode when a build exists ([below](#exact-mode-from-a-build)). |

Licence: MIT OR Apache-2.0, compatible. Determinism and locks on the path nanoanalyzer would
call: `syntax`'s lexer, parser, `identity` and `expand` use only `Vec`, `BTreeMap` and
`BTreeSet`, and no locks; `crate_expand` (line 350), `crates/resolve`, `fncache` and `front`
do not pass ([M3 to M5](#mechanical-requests)). `sim-core`'s canary switch is one process-wide
`AtomicU32` that every lex and hash reads (M6).

## Ranking

By value over risk. Each needs the request in brackets first.

1. **Parser, lexer and the tree walkers on nanorust's `Ast`** [D1, M1, M2]. Value: the parse is
   44% of the cold outline time (1306 of 2991 ms); the parser alone saves about 40% of the cold
   outline time, and `nesting.rs` (598 lines) and the parse worker's stack handling go away.
   Risk: high, a rewrite of the walkers; item-diff, edges and api must score the same.
2. **Token scans on nanorust's lexer** [M1], together with step 1.
3. **Fragment reader of `expand.rs` on `parse::fragment_end`**, run for each of the four
   editions and taken only when all agree [step 1, D2]. Value: more calls expanded for certain
   (nanorust expands 33% more items with one edition and no cfg, an upper bound). Waits for
   na-macros to land in `expand.rs`.
4. **Exact mode from a build** [D3]. Value: exact reach where a fresh build index exists. Risk
   low for nanoanalyzer (a new store space read like coverage).

Not ranked (keep): the hash, the store, the layout reader, the resolver.

## Migrated

Status: the reuse was dropped, and this page stays as a record. One fix on nanoanalyzer's
side came out of the study: a cold outline now lexes each file once, not twice. CPU is 4% to
6% lower; see [proofs](proofs/na-reuse.md).

Nothing of nanorust was migrated. No step passes the bar before its requests land: the parser fails 69% of
broken revisions, and swapping the lexer alone makes the identifier set and the nesting bound
disagree with the parser on broken input (`bench/reuse`, LEXDIFF). A wrong nesting bound can
let ra_ap_syntax overflow its stack. `expand.rs`, `facts.rs` and `resolve.rs` are held by
na-macros.

## Exact mode from a build

**What nanorust has.** The `.nrx` interface records (`crates/export`) hold every def with its
DefPathHash, kind and source span (`Record::def_span`: file, lo, hi), and MIR bodies with
`Call` terminators. But `export_mir.rs::wants_mir` exports MIR only for closures, generic
functions and cross-crate-inlinable ones, so most call edges are missing. `fncache` keys each
monomorphic function by content (`FnId`: code key, link key) and writes the `.nanorust.fnid`
section: mangled name, code key, link key. The link key hashes the callees' names, but the
callees themselves are not stored, and a mangled name has no source span.

**What it would need to emit** (D3): one section per crate, written by the codegen driver,
sorted by DefPathHash:

```text
fn     def_path_hash u128, def_path str, file str, file_blob [u8; 20] (git blob id of the
       file as read), lo u32, hi u32, body_key u128 (fncache code key, or a MIR hash for
       generics), is_test u8 (rustc's test harness marks: #[test], #[bench], doctest no)
call   caller u32 (row), callee u128 (def_path_hash), kind u8 (static, trait dispatch
       resolved after monomorphization, virtual/dyn with the trait method, fn pointer)
crate  pre_key u128 (the driver's key: sources, cfg, features, deps)
```

**How nanoanalyzer would read it**, like coverage: `build import <dir>` stores each crate's
section in a store space keyed by its pre-key and indexed by file blob id. A revision uses a
crate's record only when every file of the crate has the blob ids the record names: fresh by
construction, stale when one blob differs, and then the resolver answers as today. `impact`
takes the changed functions from `body_key` differences and walks `call` rows backwards to the
`is_test` rows; `callers` and `callees` read the rows directly. The walk is a sorted-array
reverse index, no maps.

**Expected gain**, from the measured data. On stateless (`bench/impact/baseline.json`, 30
commits) the resolver reaches 319 units for certain and 4697 as possible: 94% of the reach is
by name. An exact graph turns each into certain or absent. Its narrowing is bounded by
per-test coverage, which runs a subset of the static reach (`tests --coverage`, run
49219512586):

| Repository | Selected over history, now / with coverage | On mutants, now / with coverage | Missed |
| --- | --- | --- | --- |
| ripgrep | 74.5% / 64.8% | 59.0% / 26.6% | 0 / 0 |
| axum | 95.9% / 90.0% | 54.5% / 44.4% | 0 / 0 |
| stateless | 43.1% / 42.5% | 14.4% / 13.2% | 0 / 0 |

So a build graph selects between the two columns: at most 10 points less over history on
ripgrep, 6 on axum, 1 on stateless. ripgrep's integration tests run the `rg` binary, and a
static graph does not cross the process either. The larger gain is not precision but
certainty: missed 0 by construction through macros, generics, derives and trait dispatch, and
`callers` exact where today it is unknown. Its cost is a nanorust build of the revision, so it
fits CI, not an agent's checkout.

## Requests to nanorust

### Mechanical requests

Cheap, local, can be forwarded as they are (lines at `990d8f3`):

- **M1.** `crates/syntax/src/lex.rs:608` `eat_quoted`: end an unterminated `'` or `b'` literal
  as rustc_lexer does (at the end of the line, or at a `/`), not at the next quote or the end
  of the file; and lex an unknown prefix (`ident` right before `'` or `"`, edition 2021 on) as
  rustc_lexer does. Why: 690 of 9972 broken inputs lex differently from rustc_lexer, so a
  tool that mixes the two sees different code. Test: `bench/reuse` LEXDIFF reaches 0.
- **M2.** `lex.rs`: accept a cargo-script frontmatter (`---` fenced block after an optional
  shebang) as trivia, as rustc nightly and ra_ap_syntax do (reth `docs/cli/help.rs`).
- **M3.** `crates/resolve/src/lib.rs:7,9,55,61,157,192,197`: replace `res_cache:
  RwLock<FastMap<u64, Res>>` with a cache behind `&mut self` (a sorted `Vec` or `BTreeMap`),
  or drop it; replace the `FastMap` fields (`externs`, `globals`) with `BTreeMap` or sorted
  `Vec`s.
- **M4.** `crates/syntax/src/crate_expand.rs:350`: `Vec<Mutex<&mut PieceSlot>>` becomes
  `results.chunks_mut(n)` handed to each worker, joined at the end; `jobs == 1` takes no
  thread.
- **M5.** `crates/fncache/src/compile.rs:224` and `:647`: same, per-worker owned parts joined
  at the end instead of `Mutex`es.
- **M6.** `nanorust-syntax`: a cargo feature `canary` (on in nanorust's workspace, off for
  library users) that compiles `armed()` to `false`, so the lexer and parser read no global.
- **M7.** `crates/syntax/src/expand.rs:904` `Options`: a byte and pass budget per call
  (`EXPANSION_BYTES_MAX` is 64 MB per file; one 4 KB file takes 1.6 s).

### Design requests

- **D1. A parser that recovers.** `parse_recover(tokens, source, edition, ast)` that never
  stops: at an error it wraps the tokens it skips in an `N::Error` node, resynchronizes at the
  end of the statement or item (`;`, the `}` of the enclosing group, an item keyword), and
  goes on; the lexer's errors become `N::Error` leaves instead of an empty tree; all errors go
  to `ast.errors: Vec<ParseError>`. Valid input gives the same `Ast` as `parse`. Bar:
  `bench/reuse` BROKEN keeps at least the items ra_ap_syntax keeps (65% to 80%). Why: nanoanalyzer
  indexes every revision, including broken ones; today 69.1% of them give no tree.
- **D2. A per-call expander for an indexer.** `expand_call(rules, call_tokens, editions:
  &[Edition], budget) -> Certain(tokens) | Declined(reason)`: runs the matcher with
  `fragment_end` once per edition and declines when the editions disagree, strips no cfg, and
  parses nothing outside the call. nanoanalyzer's contract is "certain in all editions or
  decline"; today's `expand_with` picks one edition and one cfg and fails the whole file.
- **D3. A per-crate function index section** from the codegen driver, as in
  [exact mode](#exact-mode-from-a-build): every function with a body (not only the ones
  `wants_mir` keeps), its span and file blob id, its body key, its callees after
  monomorphization with the dispatch kind, and the test harness marks.
