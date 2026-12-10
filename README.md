# nanoanalyzer

**Rust code intelligence for agent swarms, as data derived from nanoversion changesets.**

Agents need go-to-definition, find-references, outlines and "what changed between these two
changesets" at whatever changeset they are on, hundreds of them at once. Today each agent runs its
own rust-analyzer: one process per checkout, often gigabytes of RAM, nothing shared between
agents or changesets. nanoanalyzer computes the index once per content and serves it the way
[nanoversion](https://github.com/nanocodexyz/nanoversion) serves trees and blame: derived lazily
from the parent's value plus the changed files, stored by content hash, cacheable in every tier.

Status: the syntactic layer (milestone 1) works over git objects. You can derive per-blob
outlines and per-tree symbol trees and run `outline`, `symbols`, `defs`, `refs` and `item-diff`
from the command line. The nanoversion object source, the frame RPC, cache tiers and the
semantic layer are still open; see [What is open](#what-is-open).

## Usage

```sh
cargo build --release
nanoanalyzer [-C <repo>] [--stats] <command> [args]
```

`<rev>` is any git revision of the repository in `-C` (default: the current directory). Each
command first derives the symbol tree of its revisions. Only trees and blobs that are not yet in
the store are read and parsed.

| Command | Result |
| --- | --- |
| `index <rev>` | Root digest of the symbol tree. |
| `outline <rev> <path>` | Items of one file with line, nesting, signature and first doc line. |
| `symbols <rev> <query> [--limit N]` | Items whose name matches: exact, prefix, substring, then subsequence. Ignores case. |
| `defs <rev> <name> [--from <path>]` | Items named `name` (it can be qualified, e.g. `net::Config`), ranked. Heuristic, see below. |
| `refs <rev> <ident>` | Files whose identifier set contains `ident`, then each line where it is an identifier token. Syntactic candidates, not resolved. |
| `item-diff <from> <to>` | Items added (`+`), removed (`-`) and changed (`~`, with `signature`, `body` or `attrs`), and `use` edges added or removed, grouped by file. |

`--stats` prints the derivation work to stderr: blobs parsed and reused, symbol tree nodes
built and reused. For `item-diff` it also prints how many nodes and outlines the diff read.

```text
$ nanoanalyzer item-diff HEAD~1 HEAD
src/lib.rs (modified)
  + fn b  pub fn b()
  ~ fn a [signature]  `pub fn a(x: u32)` -> `pub fn a(x: u64)`  :1
# 1 files: 1 added, 0 removed, 1 changed items
```

The store is `$NANOANALYZER_STORE`, else `~/.nanoanalyzer/store`. Records are files named by
object id under `v<INDEX_VERSION>/{outline,symtree}/`. Each record is written to a temporary
file and renamed into place, so concurrent writers are safe. `INDEX_VERSION` names the
encoding, the parser and its version, and the parse edition. A change to any of them gives new
keys, and old records stop matching.

## Why not something that exists

| System | What it does | What it lacks here |
| --- | --- | --- |
| rust-analyzer | In-memory Salsa server per workspace; `scip`/`lsif` batch exports | No persistent or shared index ([salsa note](https://hackmd.io/@salsa/SJVRZ33sC), [#4712](https://github.com/rust-lang/rust-analyzer/issues/4712)); RAM per process in the gigabytes; exports rebuild the whole project |
| SCIP / Sourcegraph | One index per project per commit; nearby-commit fallback ([docs](https://sourcegraph.com/docs/code-navigation/precise-code-navigation)) | Whole-project rebuild per index, so most changesets in a busy repository never get an exact one |
| Glean (Meta) | Immutable stacked databases per revision, facts owned by file units ([blog](https://glean.software/blog/incremental/)) | Closest model, but no Rust indexer |
| Kythe | Build-integrated extraction to serving tables | Its Rust indexer relied on rustc save-analysis, since removed |
| Stack graphs (GitHub) | Per-file name-binding graphs, resolved at query time ([paper](https://arxiv.org/abs/2211.01224)) | Archived in 2025; never covered traits, macros or type-directed method lookup |
| Cursor, Augment, Greptile, Serena | Embeddings, default-branch indexes, LLM summaries, or an LSP per agent | No precise answers at an arbitrary changeset |

Verdict: build a thin layer. Do not write a new Rust analyzer; reuse formats and by-products.

## Design

Two layers, because Rust's name resolution and type checking are crate-global, not file-local.

**Syntactic layer: per file, exact, cheap.** For each `.rs` file: items (kind, name,
module-relative path, span, signature text, first doc line), `mod` and `use` edges, and the set
of identifiers it mentions. This is a pure function of the file's bytes, so it is keyed by the
blob hash and shared by every changeset and branch containing that file. Per changeset, a Merkle
*symbol tree* with the shape of the root tree merges those indexes into directory nodes, rewritten
only along changed paths, like nanoversion's history tree. Cost follows the change; any server
derives identical bytes. References at this layer are by name, so they are candidates, labelled
syntactic.

**Semantic layer: per crate, keyed like a build cache.** Resolved definitions, impls and
signatures come from [nanorust](https://github.com/nanocodexyz/nanorust)'s interface records
(`crates/export`, `.nrx`): items by DefPathHash with paths, kinds, spans, types, generics, traits
and impls. They are a free by-product of builds agents already run, keyed by the driver's
pre-key, so an unchanged crate is reused across changesets. They lack use-site occurrences (no
find-references), local and expression types, and macro mapping; one more exporter section with
each body's resolved paths and method calls would add references. Until then, rust-analyzer's
SCIP output on main heads can stand in, stored per document so unchanged files dedupe.

## How the slice is built

The object source is a small trait, `ObjectSource { tree(id), blob(id) }`. The only
implementation reads git objects through one `git cat-file --batch` process. Git tree and blob
ids are content hashes, so the keying model is the one nanoversion will use. A nanoversion
client can implement the same trait later.

The parser is `ra_ap_syntax` 0.0.370 (rust-analyzer's parser), pinned exactly. Every file is
parsed as edition 2024, because the edition is a crate-level fact and an outline must depend on
the blob bytes only.

An outline holds, for each item (`fn`, `struct`, `enum`, `union`, `trait`, `impl`, `type`,
`const`, `static`, `mod`, `macro_rules`, `macro`, `use`): kind, name, container path, byte span,
line, signature and first doc line. It also holds a hash of the body tokens and a hash of the
attribute and doc comment tokens. The container path has inline modules, `Type` for an inherent
impl, `<Type as Trait>` for a trait impl, and the trait for trait items. The signature is the
header without its body, normalized so that one-line and multi-line layouts give the same text.
The outline also lists the `mod` declarations, the `use` edges (one per leaf of a use tree), and
the sorted set of identifiers in the file. The encoding is a versioned binary format.

A symbol tree node lists the `.rs` files and the subdirectories that contain `.rs` files, each
with its object id and digest. A file's digest is the BLAKE3 hash of its encoded outline. A
directory's digest is the hash of its encoded node. Nodes are stored by tree id, so derivation
stops at the first subtree that is already in the store. `item-diff` walks both trees and skips
every entry whose digest is the same on both sides.

Limits of the current queries:

- `defs` maps file paths to module paths by the `src/` layout. It uses the `use` edges of the
  `--from` file: a `crate::`, `self::` or `super::` path must match the module path exactly, and
  another crate's path matches by suffix or by crate directory name. It does not follow
  re-exports, `#[path]`, `include!` or macros.
- `refs` matches identifier tokens by name. Comments and strings do not match.
- `item-diff` matches items by container, kind, name and occurrence. A renamed item is a
  removal and an addition. A file moved without changes is reported as renamed. Items inside
  function bodies and items made by macros are not listed.
- Queries other than `item-diff` read every outline of the tree. Nodes do not yet carry
  per-subtree summaries, such as a name index, that would let `symbols` or `refs` skip subtrees.

## Milestones

1. **Syntactic.** `Derived(outline)` per blob and `Derived(symtree)` per changeset, served through
   nanoversion's frame RPC and tiers. Queries: `outline(cs, path)`, `symbols(cs, query)`,
   `defs(cs, name)` (heuristic `mod`/`use` resolution), `refs_by_name(cs, ident)`, and
   `item_diff(from, to)`: items added, removed or changed, the one rebasing and reviewing agents
   want most. Done when derivation cost follows the change, a from-scratch rebuild is byte-identical
   under a deterministic simulator, and queries hit cache above 99%.
2. **Semantic.** `Derived(crates)` per changeset (crate graph and pre-keys); serve `.nrx` records
   for `def(cs, file, offset)`, `hover`, `impls(trait|type)`, marked exact or from the nearest
   indexed record; add the references section to nanorust's exporter.

## What is open

- A nanoversion `ObjectSource`, and serving `Derived(outline)` and `Derived(symtree)` through
  nanoversion's frame RPC and cache tiers. This slice reads git objects and stores records in a
  local directory.
- The deterministic simulator check and the cache hit rate target of milestone 1. The tests
  check that two derivations from an empty store give byte-identical records.
- Per-subtree summaries in symbol tree nodes, for queries that skip subtrees.
- The semantic layer (milestone 2).

## Open questions

- Parser for the syntactic layer: this slice uses `ra_ap_syntax`. nanorust's `crates/syntax`
  (already builds a crate table for token-neutral edits) is still an option.
- Whether this lives in nanoversion as more derived kinds, or as a separate service that reads
  nanoversion objects through its client.
