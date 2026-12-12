# Design

Agents need go-to-definition, find-references, outlines and "what changed between these two
changesets" at whatever changeset they are on, hundreds of them at once. Today each agent runs
its own rust-analyzer: one process per checkout, often gigabytes of RAM, nothing shared between
agents or changesets. nanoanalyzer computes the index once per content and serves it the way
[nanoversion](https://github.com/nanocodexyz/nanoversion) serves trees and blame: derived lazily
from the parent's value plus the changed files, stored by content hash, cacheable in every tier.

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

## Two layers

Rust's name resolution and type checking are crate-global, not file-local, so there are two
layers.

**Syntactic layer: per file, exact, cheap.** For each `.rs` file: items (kind, name,
module-relative path, span, signature text, first doc line), `mod` and `use` edges, and the set
of identifiers it mentions. This is a pure function of the file's bytes, so it is keyed by the
blob hash and shared by every changeset and branch that contains that file. Per changeset, a
Merkle *symbol tree* with the shape of the root tree merges those indexes into directory nodes,
rewritten only along changed paths, like nanoversion's history tree. Cost follows the change, and
any server derives identical bytes. References at this layer are by name, so they are
candidates, labelled syntactic.

**Semantic layer: per crate, keyed like a build cache.** Resolved definitions, impls and
signatures come from [nanorust](https://github.com/nanocodexyz/nanorust)'s interface records
(`crates/export`, `.nrx`): items by DefPathHash with paths, kinds, spans, types, generics, traits
and impls. They are a free by-product of builds agents already run, keyed by the driver's
pre-key, so an unchanged crate is reused across changesets. They lack use-site occurrences (no
find-references), local and expression types, and macro mapping. One more exporter section with
each body's resolved paths and method calls would add references. Until then, rust-analyzer's
SCIP output on main heads can stand in, stored per document so unchanged files dedupe.

## How the current slice is built

The object source is a small trait, `ObjectSource { tree(id), blob(id) }`. The only
implementation reads git objects through one `git cat-file --batch` process. Git tree and blob
ids are content hashes, so the keying model is the one nanoversion will use. A nanoversion
client can implement the same trait later. Replace objects (`git replace`) are ignored when an
object is read, because the store is shared by every repository and a record must hold the
content of its id. Revisions still resolve through them, as in `git log`, so a revision across
`git replace --graft` names the commit that git shows.

In a partial clone, such as `git clone --filter=blob:none`, blobs are fetched when they are
first read. Before a derivation, nanoanalyzer lists the `.rs` blobs it will parse, asks
`git rev-list --missing=print` which of them are missing, and fetches those in one `git fetch`
from the promisor remote, without automatic maintenance. Left to `git cat-file`, git fetches
each blob on its own, and each fetch can start a detached `git gc`. A fetch that runs during
that gc fails, because the new commit-graph names commits that the fetch's stale pack list does
not have. The prefetch does not read the commit-graph, so a `git gc` that another process runs
at the same time does not break it. `refs` prefetches the files it reads the same way, because
their outlines can come from a store shared with another clone. Files other than `.rs` files
are never fetched. If the remote cannot be reached, the command fails and names the remote.

The parser is `ra_ap_syntax` 0.0.370 (rust-analyzer's parser), pinned exactly. Every file is
parsed as edition 2024, because the edition is a crate-level fact and an outline must depend on
the blob bytes only.

An outline holds, for each item (`fn`, `struct`, `enum`, `union`, `trait`, `impl`, `type`,
`const`, `static`, `mod`, `macro_rules`, `macro`, `use`): kind, name, container path, byte span,
line, signature and first doc line. It also holds a hash of the body tokens and a hash of the
attribute and doc comment tokens. The container path has inline modules, `Type` for an inherent
impl, `<Type as Trait>` for a trait impl, and the trait for trait items. The signature is the
header without its body, normalized so that one-line and multi-line layouts give the same text.
The attribute hash also covers the attributes and doc comments of fields and variants, and the
inner attributes of an item list, so a doc edit on a field is not a body change. A trailing
comma before a closing bracket is not hashed, so rustfmt's reflows are not changes. The outline
also lists the `mod` declarations, the `use` edges (one per leaf of a use tree), the file-level
code outside every item (each inner attribute, `extern crate`, macro call and extern block, with
a label and a token hash), and the sorted set of identifiers in the file. For `defs`, it also
lists the named fields, the enum variants and the items inside function bodies and other
expressions, each with kind, name, container, line and signature. Their container is the struct,
enum or variant, or the enclosing function. The encoding is a versioned binary format.

A symbol tree node lists the `.rs` files and the subdirectories that contain `.rs` files, each
with its object id and digest. A file's digest is the BLAKE3 hash of its encoded outline. A
directory's digest is the hash of its encoded node. Nodes are stored by tree id, so derivation
stops at the first subtree that is already in the store. `item-diff` walks both trees and skips
every entry whose digest is the same on both sides.

Each entry also carries two Bloom filters, about 12 bits per name: one over the names that
`defs` can find under it (items, fields and variants), one over its identifiers. `defs` and
`refs` descend only into entries whose filter contains the name, so a rare name reads a few
nodes and outlines instead of all of them. To build a directory's filters, derivation needs
the exact name sets of its subdirectories, so each node has a name record beside it (sorted
64-bit name hashes, stored by tree id). Only derivation reads the name records.

## Limits

- A file or directory name that is not UTF-8 is shown with `\xNN` for each byte that is not
  UTF-8, so `outline` takes it in that form. A backslash in a name that is followed by `x` and
  two hex digits is shown as `\x5c`, so the spelling stays one-to-one: `n\xff.rs` is the byte
  0xff, and a file named with the text `n\xff.rs` is shown and taken as `n\x5cxff.rs`.
- Symlinks and submodules are not followed, so a `.rs` file reached through a symlink is not
  indexed.
- In a treeless clone (`--filter=tree:0`), git fetches each missing tree on its own while the
  symbol tree is derived. That is slow on a large repository and can meet the `git gc` race
  that blobless clones avoid (see above). Use a blobless or a full clone.
- `defs` maps file paths to module paths by the `src/` layout. It uses the `use` edges of the
  `--from` file: a `crate::`, `self::` or `super::` path, or one that starts with a module the file declares, must match the module path exactly, and
  another crate's path matches by suffix or by crate directory name. It does not follow
  re-exports, `#[path]`, `include!` or macros.
- `refs` matches identifier tokens by name. Comments and strings do not match. A qualified
  `Type::name` keeps paths through `Type`, method calls and the definitions; it cannot tell
  which type a method call is on, and it drops paths through a type alias or a renamed import.
- `item-diff` matches items by container, kind and name. Items that share all three, such as
  `#[cfg]` variants of one function, match by attributes and body first, then by order. Items
  left over then match with generic arguments removed from the key, so `impl Foo` and
  `impl<T> Foo<T>` are one impl. This can also pair `impl Foo<A>` with `impl Foo<B>` when one
  replaces the other.
- A renamed item, or an item moved to another file, is a removal and an addition. In a split,
  only the new file with the largest share of the old file's item names is paired with it. A
  file is paired only with an added file, so code moved into a file that already existed shows
  as removed and added.
- A trailing comma is not hashed, so `(x)` and `(x,)` give the same hash.
- Items made by macros are not listed. Items inside function bodies and other expressions, named
  fields and enum variants are recorded for `defs` only: `outline` and `item-diff` do not list
  them, because the enclosing item's hashes cover them. A macro call inside a
  `mod`, `impl` or `trait` is part of that item's body. "May now be macro-generated" is a hint
  from the same file only: a macro defined or called in another file does not set it.
- `defs` and `refs` skip the subtrees whose filters do not contain the name, but a common
  name such as `new` is in most subtrees, so those queries still read most outlines. About
  0.5% of the skipped checks are false positives, which cost a read but not a wrong answer.
  `symbols` matches substrings, so it cannot use the filters and reads every outline.
- The filters and the name records make a from-scratch store about a third larger (reth:
  18 MB to 24 MB). A rebuilt directory node reads the outlines of its unchanged files and the
  name records of its unchanged subdirectories, to rebuild its filters.

## Milestones

1. **Syntactic.** `Derived(outline)` per blob and `Derived(symtree)` per changeset, served
   through nanoversion's frame RPC and tiers. Queries: `outline(cs, path)`, `symbols(cs, query)`,
   `defs(cs, name)` (heuristic `mod`/`use` resolution), `refs_by_name(cs, ident)`, and
   `item_diff(from, to)`: items added, removed or changed, the one rebasing and reviewing agents
   want most. Done when derivation cost follows the change, a from-scratch rebuild is
   byte-identical under a deterministic simulator, and queries hit cache above 99%.
2. **Semantic.** `Derived(crates)` per changeset (crate graph and pre-keys). Serve `.nrx` records
   for `def(cs, file, offset)`, `hover` and `impls(trait|type)`, marked exact or from the nearest
   indexed record. Add the references section to nanorust's exporter.

## What is open

- A nanoversion `ObjectSource`, and serving `Derived(outline)` and `Derived(symtree)` through
  nanoversion's frame RPC and cache tiers. The current slice reads git objects and stores
  records in a local directory.
- The deterministic simulator check and the cache hit rate target of milestone 1. The tests
  check that two derivations from an empty store give byte-identical records.
- The semantic layer (milestone 2).

## Open questions

- Parser for the syntactic layer: the current slice uses `ra_ap_syntax`. nanorust's
  `crates/syntax` (already builds a crate table for token-neutral edits) is still an option.
- Whether this lives in nanoversion as more derived kinds, or as a separate service that reads
  nanoversion objects through its client.
