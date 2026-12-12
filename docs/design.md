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
client can implement the same trait later.

The parser is `ra_ap_syntax` 0.0.370 (rust-analyzer's parser), pinned exactly. Every file is
parsed as edition 2024, because the edition is a crate-level fact and an outline must depend on
the blob bytes only.

An outline holds, for each item (`fn`, `struct`, `enum`, `union`, `trait`, `impl`, `type`,
`const`, `static`, `mod`, `macro_rules`, `macro`, `use`): kind, name, container path, byte span,
line, signature and first doc line. An unnamed `const _` is listed under the name `_`. It also holds a hash of the body tokens and a hash of the
attribute and doc comment tokens. The container path has inline modules, `Type` for an inherent
impl, `<Type as Trait>` for a trait impl, and the trait for trait items. The signature is the
header without its body, normalized so that one-line and multi-line layouts give the same text.
The attribute hash also covers the attributes and doc comments of fields and variants, and the
inner attributes of an item list, so a doc edit on a field is not a body change. A trailing
comma before a closing bracket or the `>` of a generic list is not hashed, so rustfmt's
reflows are not changes. The comma of a one-element tuple, `(x,)`, is hashed, because it
changes the meaning. rustfmt also wraps a match arm or closure body in braces when it no longer
fits, and adds or removes the `;` after a `return`, `break` or `continue` that ends a block
(`trailing_semicolon`) and the comma after a match arm whose body ends in a block
(`match_block_trailing_comma`), so a match arm `=> { x }` hashes like `=> x,`, a closure
`|v| { x }` like `|v| x`, and that `;` and the commas that end match arms are not hashed. A block with a statement, an attribute, a label or a
modifier such as `unsafe` or `async` keeps its braces. The outline
also lists the `mod` declarations, the `use` edges (one per leaf of a use tree), the file-level
code outside every item (each inner attribute, `extern crate`, macro call and extern block, with
a label and a token hash), the items that calls of the file's own `macro_rules!` generate, and
the sorted set of identifiers in the file. The encoding is a
versioned binary format.

A symbol tree node lists the `.rs` files and the subdirectories that contain `.rs` files, each
with its object id and digest. A file's digest is the BLAKE3 hash of its encoded outline. A
directory's digest is the hash of its encoded node. Nodes are stored by tree id, so derivation
stops at the first subtree that is already in the store. `item-diff` walks both trees and skips
every entry whose digest is the same on both sides.

## Limits

- Blobless clones (`--filter=blob:none`) can fail: when git fetches a missing blob on demand
  from inside the long-lived `git cat-file --batch`, the fetch can abort with a commit-graph
  error, while `git cat-file` run alone fetches the same blob. Use a full clone for now.
- `defs` maps file paths to module paths by the `src/` layout. It uses the `use` edges of the
  `--from` file: a `crate::`, `self::` or `super::` path must match the module path exactly, and
  another crate's path matches by suffix or by crate directory name. It does not follow
  re-exports, `#[path]`, `include!` or macros.
- `refs` matches identifier tokens by name. Comments and strings do not match.
- `item-diff` matches items by container, kind and name. Items that share all three, such as
  `#[cfg]` variants of one function, match by attributes and body first, then by order. Items
  left over then match with generic arguments removed from the key, so `impl Foo` and
  `impl<T> Foo<T>` are one impl. This can also pair `impl Foo<A>` with `impl Foo<B>` when one
  replaces the other.
- A renamed item is a removal and an addition. In a split, only the new file with the largest
  share of the old file's item names is paired with it, and a file is paired only with an
  added file.
- An item removed from one file and added to another, with the same kind, container (generic
  arguments aside), name and body hash, is a move, whatever the files' status. The pair must be
  the only removed and the only added item with that key, so moves of several items that look
  the same, such as two empty `fn new() {}` of the same container, stay removals and additions.
  A move with a new body is a removal and an addition. A `mod` is never a move.
- Inside a macro's token tree the syntax is unknown, so a one-element tuple is recognized by
  shape: a parenthesized group with one comma at its end and no name, `>`, `)`, `]` or `!`
  right before it. The `>` of `->` or `=>` does not count. A `>` there is a plain token, so a
  comma before it is hashed. Other trailing commas in macro arguments are not hashed, because
  rustfmt adds them to a vertical layout, so a macro whose rules tell `m!(x)` from `m!(x,)`
  hides that edit (test `trailing_comma_in_macro_arguments_that_the_macro_distinguishes_is_a_change`,
  ignored).
  The braces of a match arm or closure and the `;` after a final `return` are kept there, so
  rustfmt's layout changes inside macro arguments, such as a closure in `assert!(..)`, and
  inside `macro_rules!` bodies count as body changes.
- A call of a `macro_rules!` defined earlier in the same file, in the same module or an
  enclosing one, is expanded to list the items it generates, and `item-diff` compares them like
  written items. The expander handles literal tokens, groups, repetitions, and the fragments
  `ident`, `lifetime`, `literal`, `tt`, `block`, `vis`, `ty`, `path`, `expr`, `stmt`, `pat` and
  `pat_param`. A fragment that spans several tokens ends at the first token that may follow it
  by the `macro_rules!` follow-set rules, outside groups, generic lists (in an `expr` or a
  `pat`, those of a turbofish or a leading qualified path) and the parameters of a closure
  that starts an `expr`. A call does not expand if a rule uses another fragment (such as
  `item` or `meta`), if no rule matches, if an `expr` holds a `|` that may start a closure
  elsewhere, or if the expansion does not parse. Calls inside an expansion are not expanded.
- Other items made by macros, and items inside function bodies, are not listed. A macro call
  inside a `mod`, `impl` or `trait` is part of that item's body. "May now be macro-generated"
  is a hint from the same file only: a macro defined or called in another file does not set
  it.
- Queries other than `item-diff` read every outline of the tree. Nodes do not yet carry
  per-subtree summaries, such as a name index, that would let `symbols` or `refs` skip subtrees.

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
- Per-subtree summaries in symbol tree nodes, for queries that skip subtrees.
- The semantic layer (milestone 2).

## Open questions

- Parser for the syntactic layer: the current slice uses `ra_ap_syntax`. nanorust's
  `crates/syntax` (already builds a crate table for token-neutral edits) is still an option.
- Whether this lives in nanoversion as more derived kinds, or as a separate service that reads
  nanoversion objects through its client.
