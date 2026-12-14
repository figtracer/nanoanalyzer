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
their outlines can come from a store shared with another clone. A stored node does not mean
that the outlines under it can be read: a damaged record reads as missing. So `item-diff`,
`defs`, `refs` and `symbols` list the outlines they will read, and fetch the blobs of the
missing ones in one fetch before they parse them again. The index remembers the blobs that it
fetched this way, so reading each outline afterwards does not ask git again. Files other than `.rs` files
are never fetched. If the remote cannot be reached, the command fails and names the remote.

The parser is `ra_ap_syntax` 0.0.370 (rust-analyzer's parser), pinned exactly. Every file is
parsed as edition 2021, because the edition is a crate-level fact and an outline must depend on
the blob bytes only. For stable code the parser reads 2021 and 2024 the same: the two differ
in `gen`, a keyword from 2024 on (for `gen` blocks, which are not stable) and a name before,
and in the `#"` that 2024 reserves. Parsed as 2024, items that 2021 code names `gen`, such as
syn's `mod gen` and rand's `Rng::gen`, were lost.

An outline holds, for each item (`fn`, `struct`, `enum`, `union`, `trait`, `impl`, `type`,
`const`, `static`, `mod`, `macro_rules`, `macro`, `use`): kind, name, container path, byte span,
line, signature and first doc line. An unnamed `const _` is listed under the name `_`. It also holds a hash of the body tokens and a hash of the
attribute and doc comment tokens. The container path has inline modules, `Type` for an inherent
impl, `<Type as Trait>` for a trait impl, and the trait for trait items. The signature is the
header without its body, normalized so that one-line and multi-line layouts give the same text.
The signature of an item of an extern block starts with the block's header, such as
`extern "C"`, and its attribute hash covers the block's attributes, such as `#[link]`.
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
also lists the `mod` declarations, the `use` edges (one per leaf of a use tree, with the
visibility and the attribute hash of its `use` item), the file-level
code outside every item (each inner attribute, `extern crate`, macro call and extern block, with
a label and a token hash), the items that calls of the file's own `macro_rules!` generate, and
the sorted set of identifiers in the file. For `defs`, it also lists the named fields, the enum
variants and the items inside function bodies and other expressions, each with kind, name,
container, line and signature. Their container is the struct, enum or variant, or the enclosing
function. The encoding is a versioned binary format.

A symbol tree node lists the `.rs` files and the subdirectories that contain `.rs` files, each
with its object id and digest. A file's digest is the BLAKE3 hash of its encoded outline. A
directory's digest is the hash of its encoded node. Nodes are stored by tree id, so derivation
stops at the first subtree that is already in the store.

`item-diff` does not derive symbol trees. It walks the two git trees, skips every subtree and
file whose git id is the same on both sides, and reads the outlines of the `.rs` files that
differ, parsing the ones that are not in the store. Git ids are content hashes, so its cost
follows the change also from an empty store: a one-file edit parses two blobs, however large
the repository. A file whose blob changed but whose outline did not, such as after a comment
edit, is read and compared, and gives no change.

Each entry also carries two Bloom filters, about 12 bits per name: one over the names that
`defs` can find under it (items, fields and variants), one over its identifiers. `defs` and
`refs` descend only into entries whose filter contains the name, so a rare name reads a few
nodes and outlines instead of all of them. To build a directory's filters, derivation needs
the exact name sets of its subdirectories, so each node has a name record beside it (sorted
64-bit name hashes, stored by tree id). Only derivation reads the name records.

## Resolved edges

`callers`, `callees`, `refs --resolved` and `defs --at` resolve paths from syntax and
manifests alone: no build. The type of a receiver is followed only through steps that the
syntax makes certain. The rule is that an answer is exact or it is `unknown` with a reason.
Measured against rust-analyzer, 99.98% or more of the resolved sites agree
([results](results.md#resolved-edges)).

Three layers, each a function of the one before:

1. **Facts**, one record per `.rs` blob (`src/facts.rs`, store space `facts`). Flat tables
   with `u32` indices and interned names: scopes (the file, inline modules, blocks that
   declare items), `mod` declarations, definitions sorted by `(owner, scope, name)`, `use`
   leaves sorted by `(scope, name)`, impl and trait headers, and sites. A site is a path or a
   method call with its line, column, scope and enclosing item. Types are rows (`types`),
   and the value of a receiver is a row of `exprs`: a constructor, a call, a field, a
   binding's source, each pointing at the rows that it is made of. Equal rows are stored
   once. The rules of each `macro_rules!` are rows too: for each argument, whether the rule
   takes an expression and writes it where the call is. A record depends only on its blob,
   so a body edit rebuilds one record. Only the edge commands write facts.
2. **Layout** (`src/layout.rs`), read at query time from the `Cargo.toml` blobs: packages,
   their targets (library, binaries, tests, examples, benches, build script), editions, and
   dependencies by path, by `workspace = true`, or through a `[patch]` table of the workspace
   root whose package version meets the requirement. The reader takes the TOML subset that
   manifests use, and gives no crate for a manifest that it cannot read.
3. **Resolver** (`src/resolve.rs`), a chain of states: `Loaded` (files, facts, layout), then
   `Laid` (the module tree of every crate, from `mod` declarations and `#[path]`), then
   `World` (the impls of every type, sorted by type and by trait). A path walk is a state
   machine over `Step`: `Module`, `Def`, `TraitFn`, `External` or `Unknown(reason)`.

What resolves:

- names through the scope chain: block items and imports, the module's items, named imports,
  then globs (with visibility, so a private item is not imported), then crate names;
- `self`, `super`, `crate`, `::name`, `extern crate` renames, and paths into other crates of
  the repository through their manifest dependencies;
- `pub use` chains, renames and glob re-exports, to the definition. Import cycles end at the
  least fixpoint;
- `Type::item` and `Self::item` through inherent impls, enum variants and plain type aliases.
  An item that only a trait impl has resolves if the trait has no generic arguments, and an
  associated type resolves to the trait's declaration;
- `Trait::function(..)` to the trait's function, as a dispatch;
- method calls where the type of the receiver follows from the syntax. The type starts at a
  declared type (`self`, a parameter, a `let` or closure parameter with a type, a field, a
  const), a struct literal or constructor, or the return type of a resolved call (`-> Self`
  included). It goes through `&`, `*`, `?`, `.await`, a field, `Box`/`Rc`/`Arc`/`Pin`, a
  `Deref` impl of the repository, an element (`for x in list`, `list[i]`) of a `Vec`, slice
  or array, the payload of `Some`/`Ok`, and the one field of a variant or tuple struct of the
  repository in a pattern. A binding is the one in scope at the call; a name that a macro
  statement is given alone (`pin!(x)`), on the left of `=`, or in arguments that are not
  expressions is a local of unknown type after it. A method of a trait of the
  standard library that the type has (`next` of `Iterator`) is unknown on a `Box`, `Rc`,
  `Arc` or `Pin` of it: the pointer has the trait too. The method is the
  inherent one, then the one of a trait impl of the type (or the default of its trait),
  then the one of the `Deref`
  target, as rustc looks. An impl for `&Type` gives `Type` its methods that take `self`, as
  methods by reference, and is no answer for one that takes `&self`. A method of a trait
  impl is unknown if its trait may be out of
  scope at the call while the type has another method of the name;
- a receiver with bounds (`T: Trait`, a `where` clause, `impl Trait`, `dyn Trait`): a
  dispatch to the one bound trait or supertrait that declares the method, with the impls in
  the repository. It is unknown if a bound of another crate may have the method, or a
  blanket impl of the standard library (`Into::into`);
- a method on a type of the standard library (`Vec`, `Option`, `Result`, a slice, an
  iterator, a type of another crate) is `external`, unless a trait or a macro of the
  repository may declare a method of that name;
- calls in the arguments of the standard macros that take expressions (`assert_eq!`,
  `println!`, `vec!` and 17 more), which are parsed as expressions;
- calls in an argument of a `macro_rules!` of the repository, if every rule of every macro
  of that name takes the argument as `$x:expr` and writes it as code of the place of the
  call: not under a module, impl or trait of the macro, not in a block beside an item or
  import of the macro, not beside an item at the top of the macro for a call in a body, not in the arguments of another macro (`rgtest!(name, |dir, cmd|
  { .. })`, `assert_ready!(fut.poll())`);
- items in the braces of a macro call in a module, as `cfg_rt! { fn spawn() {} }`, if every
  rule of every macro of that name is `($($i:item)*) => { $( #[..] $i )* }`: the items are
  items of the module. The braces are read as items in a scope of their own, and the
  resolver takes the scope only after it has checked the macro;
- `mod name;` at the top of the braces of any macro call, as `cfg_unix! { mod sys; }`, if its
  file is where a declaration at that place puts it;
- with `--macros` (the `macros` argument of the MCP tools), what a call of a
  `macro_rules!` of the repository writes, if the call expands (`src/macros.rs`): its name
  alone (`m!`) gives the macro for certain in rustc's textual scope (the last definition before it in the module or a parent, or in a `#[macro_use]`
  module before it, with no `cfg` twin and no module whose macros cannot be read), the
  expander matches it, and the expansion parses at the call with no local of the macro
  named like a name of the call. The expansion replaces the call in the file's text, round
  by round (8 at most; a macro's calls of itself expand in the same round), and the file's
  facts and API rows are read from that text. A token from the call keeps its place; a
  token that the macro writes has none, and a site that names an item it names is unknown.
  serde_core's `crate_root!` declares its module tree this way. Expansion is off by default:
  it costs 1.5 to 7 times the cold time of a run ([results](results.md#resolved-edges)). The
  default stays off until that cost is within the speed bar, through delta-encoded expanded
  facts and fewer parses for recursive macros. Expanded facts are stored apart
  (`macro-facts/`, with the marks that expansion reads), so a world built one way never reads
  the other's records.

What is unknown, never guessed, each with its reason in the output:

- method calls on any other receiver: a generic return type, a tuple or a closure parameter
  without a type, a type that a macro declares, a method that only a derive or a blanket
  impl gives, and a method of a name that a blanket impl of the repository (`impl<T>
  Trait for T`, `for &T`) or an impl for a pointer (`for Box<Type>`) has, unless the
  blanket impl needs `Fn` or a trait of the repository that the type has no impl of. A
  method is unknown if the receiver may be behind more references than the method takes
  (`&&T` for `&self`, `&T` for `self`) and an impl for `&T` may have its name: one of its
  trait in another crate, one of the standard library (`Iterator` for `&mut I`), or a
  blanket one of the repository. A `clone` is of the receiver's type only if the type has
  no `Deref` impl: else it may not be `Clone`, and the clone is of the target. A method is
  unknown if a macro call of its file may
  declare its `cfg` twin;
- names in a scope with a macro call in item position that is not read as items, unless an
  item or named import of the scope binds them (the macro may declare any name); a name
  that the braces of such a call also declare; and calls in the arguments of other macros;
- names in a block with a macro statement of the repository that may declare an item of
  that name, as `mk!();` with `fn name() {}` at the top of its transcriber: the item is in
  scope in the whole block, before the call as well;
- names behind a glob of an unknown module, or shadowed by a glob of another crate;
- two definitions of one name (two `#[cfg]`s), generic parameters and locals, `<T as
  Trait>::` paths, trait and derived items with no written impl, impls of traits with generic
  arguments, items of another crate's type that a trait impl of the repository may define;
- files in no crate, crates of edition 2015 (their paths resolve by other rules), unread
  manifests, and a file that two crates include with different answers.

Limits:

- The answer is for the code as written, under every `cfg` at once. Two `cfg` twins give
  `unknown`; code that a `cfg` disables resolves like any other.
- The macro namespace is not modelled: a `use` of a macro resolves to the module or item of
  that name, if there is one.
- A macro is found by its name: the arguments of a standard expression macro are read as
  its own only if the repository has no macro of that name, and a macro of another crate
  that is named like a `macro_rules!` of the repository, and brought in by `#[macro_use]`,
  is read as that one. A macro statement of another crate is taken to declare no item in its
  block (`thread_local!` does).
- Without `--macros`, the items, modules and calls that a `macro_rules!` of the repository
  writes are unknown (`macro in scope`, `macro arguments`). With it, a macro call by path
  (`$crate::m!`, `crate::m!`), of a macro of another crate, or with a
  `cfg` twin of its macro (serde's `crate_root!` in `serde`) does not expand: the modules it
  declares are not followed and their files are in no crate.
- A type has at least the references of its value, not always the same number. `self` has
  those of its parameter (`&self`), and one more in an impl for `&Type`.
- `callers` lists the calls, and as unknown a function that is named as a value (`map(f)`,
  a function pointer) and an operator of its name (`==` for `eq`, `+` for `add`, `-x` for
  `neg`): an operator is a site that is always `unknown: operator`, also on primitives. An
  index (`a[i]`), an implicit call (`.await`, `?`, `for`), a name in the tokens of an unread macro (`criterion_group!(benches, f)`) and
  a `use` leaf are not listed.
- Resolution runs over every site of the name at each query: nothing resolved is stored.

## swarm

`swarm` answers "which of these N branches step on each other, and in what order should they
land" without a checkout or a merge. Each branch costs one `item-diff` from its merge base,
which reads only the changed files' outlines from the store.

The command is a chain of states, each a type in `src/swarm.rs`: `Refs` (arguments),
`Resolved` (head and merge base of each branch), `Diffed` (rows), `Joined` (collisions) and
`Report` (merge order and rebases). Only `Resolved -> Diffed` reads the store.

Each change becomes a fixed-size row `Touch { item: u64, branch: u16, container: u64, key:
u32 }`. `item` and `container` are the first 8 bytes of the BLAKE3 hash of the long ids;
`key` indexes the display data. Rows sort by `(item, branch)`. A run of equal `item` with two
branches is a same-item collision; the same rows sorted by `(container, branch, item)` give
the same-container ones. For the signature-use class, each item that a branch adds or changes
lists the identifier tokens in its span as `Mention { name: u64, branch, key }` rows, sorted
by name; each signature change looks up its name with a binary search. There are no hash
maps: every join is a scan or a search of a sorted slice.

The merge order is a topological sort of "lands before" edges: a signature change before the
branch that collides with it. Ready branches go by tier (signature changers that collide,
then other colliding branches, then disjoint ones) and then by the order given. A cycle is
broken by the same rule.

Limits of `swarm`:

- Collisions are by item, not by line. Git conflicts when two edits touch adjacent lines,
  whatever the items, and merges two edits of one long item that are far apart. The
  same-file class covers the first case at the cost of false alarms; see
  [results](results.md#swarm).
- Ids come from file paths, as in `defs`, not from the module tree. `#[path]` modules and
  `#[cfg]` variants of an item share an id.
- The signature-use class matches names. It misses uses through a renamed import or a method
  call on a value whose type it does not name, and it flags uses of another item with the
  same name.
- The diff of each branch is computed on each run; nothing is stored per branch.

## impact and tests

`impact` and `tests` (`src/impact.rs`) go through five states, each a type: `Range` (two
trees), `Sides` (the item-diff, the changed paths, both revisions loaded), `Scoped` (the
changed units of each side, and the changes that select whole packages), `Cone` (for each
unit, its level and its step to a change) and `Selection`.

A revision is loaded as the resolver's world plus a `marks/<blob id>` record per file
(`src/marks.rs`), a pure function of the bytes like the outline and the facts: the file's
units (items, impls, macro definitions, item-position macro calls, documentation tests) in
file order, and every identifier that may name something, sorted by `(name, offset)`. The
facts say what a token resolves to; the marks say that a token is there, also where the
facts have no site (macro tokens, attribute strings, doc tests). A token with no exact
answer is a use of every unit of its name, through `use .. as` aliases. So the walk misses
an edge only where no chain of names leads from a test to a change.

The walk is a breadth-first search over global unit indices: flat `Vec`s of levels, next
units and steps, the uses of each name looked up once and kept in a sorted `Vec`, and the
sites of a file by offset, built on first use. The names of every distinct blob are hashed
once, into a sorted `(hash, file, symbol)` table, so a lookup hashes nothing.

A name with no exact answer reaches only crates that can see the unit. Code in a
procedural macro crate runs in the compiler with only its dependencies, so it names other
crates' items only in the tokens it writes (`quote!`); those edges go to the units that
call the crate's macros (by the `#[proc_macro]` function names and `proc_macro_derive`
names), in crates that can see the unit. A `macro_rules!` without `#[macro_export]`
expands only in its own crate. A macro call resolves through `use .. as`; in an impl it
declares associated items only, which reach whoever names the impl's type or trait. A
changed lockfile is diffed package by package: a package is reached when any entry in its
locked dependency closure is new, gone or different. A changed manifest is diffed key by
key. A changed file outside every crate reaches the units whose string literals name it. A unit is expanded at most twice: when it is
first reached, and when a certain chain reaches a unit that was possible. Both sides are
walked, so a test that used a removed item is selected by its old place if it still exists.

## api, history and coverage

**api.** One record per blob (space `api`, format `NAAP` 1) holds what a file adds to a
public API: its items with visibility, signature parts (generics, bounds, params, return,
receiver, ABI, qualifiers), attributes that matter to semver (`non_exhaustive`, `repr`,
`must_use`, `deprecated`, `doc(hidden)`), fields and variants, trait items with or without
defaults, and the trait impls and derives of each type. A side loads the records of every
library crate of a revision and walks its public paths from the crate root through the
resolver's world: `pub mod`, `pub use` (globs and renames), and the associated items of each
public type. Two sides are compared path by path; each finding is a rule with a class. A
change that the rules cannot decide (a re-export through a macro, a changed type that may
still coerce, an impl that a blanket impl may give) is `unknown` with its reason, not a guess.
The verdict counts certain findings only. Removed or changed holders (a type that is gone)
hide the findings of their children, so one removal is one finding.

**history.** The walk is git's `log -- <path>` with first-parent simplification, in process:
a commit is read when the file's blob differs from the first parent's. With a commit-graph
file (or a split chain), parents, root trees and times come from it by position, and a
changed-path Bloom filter (v1 for ASCII paths, v2) answers "not changed" for a commit
without reading its trees. A filter's "maybe" reads the trees as before, so the answer is the
same with or without the graph (`history_is_the_same_with_the_commit_graph`). Subjects and
dates are read from a commit object only for the steps shown. The item is followed by
outline: same name and kind in the parent's blob, else a rename (same kind, container and
body hash under another name), else a move (a file changed in the same commit that lost an
item of that body).

**coverage.** Line coverage is imported, not derived, so its record (space `coverage`,
format `NACV` 1) is keyed by the file's blob: `(line, count)` pairs, and per named test the
lines it ran. An item's coverage is computed at read time from its outline span, so a change
in how items are cut needs no import again. Any revision where the file has the same blob sees
the same coverage.

**Per-test coverage of a suite.** `coverage import <rev> --suite` stores, under the tree of
`<rev>` (space `suite`, format `NACS` 1), the sorted test names; a test's id is its index.
Each blob gets one record (format `NACB` 1, keyed by tree and blob): the item count, a
fingerprint of the items' kinds and spans, a bitset of the items with an instrumented line,
and for each test that ran an item, its id (delta-coded) and a bitset over the items. In
memory the rows are one `Vec<u64>`, row after row, so ruling a test reads one word per
change. The record is by item, not by line, because the rule asks only which functions a
test ran; the fingerprint makes a record of other items unusable rather than wrong.

`tests --coverage <rev>` is a state over the `Selection`: `Ruling::of` takes the picks, walks
again from the changes that are not soft (`Selection::hard`), and for each soft change looks
up its old function's bits; `Ruling::keep` gives a test's reason to stay (`Kept`: whole,
certain, reached, ran a change, or stale) or none. `Narrowed` holds the verdicts and the
dropped names per pick, which the nextest and cargo commands leave out. If `<rev>` is not
the range's `from`, `<rev>..<from>` is ruled the same way first, and a test that it keeps is
kept.

## Limits

- A file or directory name that is not UTF-8 is shown with `\xNN` for each byte that is not
  UTF-8, so `outline` takes it in that form. A backslash in a name that is followed by `x` and
  two hex digits is shown as `\x5c`, so the spelling stays one-to-one: `n\xff.rs` is the byte
  0xff, and a file named with the text `n\xff.rs` is shown and taken as `n\x5cxff.rs`.
- The parser recurses with the nesting of the code, freeing a tree recurses with its depth,
  and building a tree takes time that grows with the square of its depth. So before it parses
  a file, `outline::parse` reads a bound on its nesting from the tokens (`src/nesting.rs`),
  and refuses the file if the bound is over `MAX_NESTING`, 4096. The parser takes the same
  tokens, so a file is lexed once. The bound counts delimited
  groups and the chains that nest without them: paths, binary operators, method calls,
  prefix operators, `else if`, closures and generic arguments. It counts the tokens of macro
  token trees and attributes too, since the parser reads a token tree as code where it takes
  no macro call, and it ends a chain only where the parser has ended every construct in it,
  also after a syntax error (see `src/nesting.rs`). The command then stops with one line,
  such as `nanoanalyzer: src/deep.rs:2: code nests too deeply to parse (nesting 10009, limit
  4096)`. A macro expansion over the limit does not expand, as one over the matcher's step
  budget. The largest bound of the 123798 files of the cargo registry, reth and stateless is
  815 (`time-0.3.55/tests/integration/util.rs`); reth's is 128 and stateless's 74. No local
  macro expansion in them is over the limit.
- The bound is read from tokens, so it follows the parser's recursion, and its error recovery,
  only as far as that was checked; rounds 6 and 7 found shapes that it missed. So the CLI
  parses in a child process (`src/worker.rs`): the same binary, run with the hidden argument
  `__parse-worker`, started at the first file a command parses and kept for the rest of it.
  It gets the text of each file on stdin and answers with the encoded outline on stdout. It
  ends when its input ends, and on Unix within about 0.1 s of the end of the command, even in
  the middle of a parse, since it checks that its parent still runs. A
  stack overflow, or any other crash, in the parser or in a macro expansion then ends the
  child, not the command. The file goes to a fresh child once, since `ra_ap_syntax` frees
  trees a while after parsing and a child may die freeing the tree of a file whose outline it
  has already sent. If a fresh child dies on it too, the command stops with one line, such as
  `nanoanalyzer: src/x.rs: the parser overflowed its stack`. Whether such a file fails can
  depend on timing, when only freeing its tree overflows, but an outline that the child sends
  is always complete. The child gives byte-identical records: on all 123798 files above, the
  outline of the child and of `outline::parse` in the same process are equal. There is no
  deadline: a deadline would make the result depend on the load of the machine. On Linux the
  child runs `/proc/self/exe`, the same file even after a rebuild; elsewhere it runs the path
  of the current executable, so replacing the binary during a command is outside this
  contract. The child costs one process per command that parses, and on a cold `index` of
  reth (1400 files) 3 to 4% more CPU time and 4 to 5% more wall time; a command that parses
  nothing starts no child. The library's `outline::parse` still parses in the calling
  process.
- A derivation or an `item-diff` with more than one file to parse parses them first in
  several children at once: one per CPU, at most 8 (`MAX_PARSE_PROCESSES`). It reads the blobs
  in batches of 256, splits each batch up front into one contiguous slice per child, of about
  equal size, and joins the threads that drive the children before it uses the results.
  Before each batch it drops the files that another command stored meanwhile, so that
  commands started together on one store share most of the parsing. The outlines stay in
  memory until the walk stores them, so the records and the counters are those of a serial
  parse, except the number of parse processes. A file that fails there is parsed again in the
  walk, which reports it with its path. For reth the outlines held at once are about 14 MB.
- In the child, each file is parsed on a thread with a 32 MB stack (`PARSE_STACK`). It holds
  parsing at the limit (up to 1.2 KB a level, 5 MB) and the macro matcher's step budget
  (about 28 MB in a test build, 12 MB in a release build). On Linux with glibc, all threads
  share one malloc arena, since glibc reserves 64 MB of address space for each arena and under
  `ulimit -v` that left no room for the heap. `ra_ap_syntax` frees trees on a thread of its own
  with the default 2 MB stack. Freeing takes 80 bytes a level of the tree, and a tree is at
  most about 3 levels for each unit of the bound, so that stack holds the deepest tree that the
  limit admits. Test builds optimize the parser and rowan (`Cargo.toml`), since unoptimized
  they take 480 bytes a level.
- Deriving and querying recurse once per directory level. Directories that nest deeper than
  2048 levels, git's own `core.maxTreeDepth`, stop the command with `nanoanalyzer:
  directories nest deeper than 2048 levels`. Each command runs on a thread with a 32 MB stack
  (`COMMAND_STACK`), whatever `ulimit -s` gives the main thread: 2048 levels fit in 2 MB in a
  release build and in 8 MB in a test build.
- A failed allocation prints `nanoanalyzer: out of memory (allocating N bytes)` and exits
  with status 1, where Rust would abort; in the child, the command stops with that line after
  the file's path. A parse thread that cannot start prints `cannot start a thread to parse`,
  a command thread `cannot start the command thread` and a child that cannot start `cannot
  start the parse process`, each with status 1.
- Each item holds its whole container path, so memory and the outline record grow with the
  square of the nesting of modules, impls and bodies: 4500 nested `mod` blocks, a 45 KB file,
  take 0.9 GB of memory and a 39 MB record to index.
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
- `item-diff` matches items by container, kind and name. Names are compared as written; rustc
  compares them in Unicode normal form C, so a name respelled in another form is a rename. Items that share all three, such as
  `#[cfg]` variants of one function, match by attributes and body first, then by order. Items
  left over then match with generic arguments and lifetimes removed from the key, so
  `impl Foo` and `impl<T> Foo<T>` are one impl, and so are `impl<'a> Tr for &'a A` and
  `impl Tr for &A`. This can also pair `impl Foo<A>` with `impl Foo<B>` when one
  replaces the other. Containers pair before their items, and an item pairs only with one in
  the same container: in the containers that paired, or in two with the same kind, name,
  signature and attributes, as when an impl is split in two. So a method moved from
  `impl<T> Foo<T>` to `impl Foo<u8>`, or a function moved between the `#[cfg]` variants of a
  module, is a removal and an addition.
- A renamed item is a removal and an addition. In a split, only the new file with the largest
  share of the old file's item names is paired with it, and a file is paired only with an
  added file.
- An item removed from one file and added to another, with the same kind, container (generic
  arguments and lifetimes aside), name and body hash, is a move, whatever the files' status. The pair must be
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
  enclosing one, or in a `#[macro_use]` module before the call, is expanded to list the items
  it generates, and `item-diff` compares them like written items. After a `#[macro_use] mod x;`
  (or a module whose `cfg_attr` names `macro_use`), a call of a macro defined before it is not
  expanded, because `x.rs` may define a macro of the same name. The expander handles literal
  tokens, groups, repetitions, and the fragments `ident`, `lifetime`, `literal`, `tt`, `block`,
  `vis`, `ty`, `path`, `expr`, `stmt`, `pat` and `pat_param`. It reads tokens as rustc reads
  them in a call: a name by its token kind, so `℘` and `a·b` are names; `<-` as one token,
  split where generic arguments open, as in `Foo<-1>`; and a doc comment as its
  `#[doc = ".."]` attribute, two token trees (three for `//!`). It skips a doc comment in a
  matcher, as rustc does. A rule does not match where rustc does not start its fragment (as
  `+` for an `expr`, `&` for a `path`). A `vis` takes the group after `pub` only if it is `(crate)`,
  `(self)`, `(super)` or `(in path)`, and an empty `vis` does not match at the end of the call
  or of a group, where rustc does not try it. Otherwise a `ty`, `path`, `expr`, `stmt` or `pat` is read
  by a sub-grammar of Rust that takes only the tokens rustc takes, and ends only before a token
  where rustc ends it in every edition (as the name `b` after `a`, or `,` after an `expr`).
  Where the reader cannot tell, the call is not expanded at all, because a guess can select
  another rule and list items that rustc never generates. The edition is unknown, so a call is
  not expanded where the editions read a fragment differently: `async`, `dyn`, `try` and `gen`,
  `_` and `const { .. }` in an `expr`, `|` at the top of a `pat`, and anywhere in the call a C
  string literal `c".."`, a raw lifetime `'r#a` or a `k#` name, each one token from edition
  2021 and several before. rustc compares names in Unicode normal form C, which the expander
  does not compute, so a call where a literal name in a matcher meets a name that differs from
  it and is not ASCII is not expanded either. Nor is it where the reader
  stops short of rustc: a `stmt` that is an item, has an attribute or starts with a keyword
  other than `let`; `break`, `return`, `while`, `for`, `if let` and a block label in an `expr`;
  a range pattern; an operator after a range; and a `>=` or `>>=` glued to the `>` that ends
  generic arguments, as in `m!(Vec<u8>= x)`. On the registry sources of 3,528 crate versions,
  99.4% of the calls that the earlier reader expanded still expand, and all of reth's and
  stateless's do. A call also does not expand if a rule uses another fragment (such as `item` or
  `meta`), if no rule matches, or if the expansion does not parse. No call expands of a macro
  whose definition rustc rejects: an unknown or missing fragment specifier, a binding named
  twice, `?` with a separator, a repetition without an operator or one that matches no tokens,
  rules without a `;` between them, or a fragment followed by a token outside its follow set.
  The same holds for a transcriber that rustc rejects: a repetition without an operator, `?`
  with a separator, or a `$` before a token that is not a name or `(`. That includes `$$` and
  `${..}`, which are unstable in rustc 1.98.
  The follow set of `pat` is taken from edition 2021, which does not allow `|`, since the
  edition is unknown. For the same reason a rule whose matcher holds a C string, a raw
  lifetime or a `k#` name matches no call for certain: a call that reaches that rule is not
  expanded. `$crate` in a matcher is one token, also before `:ident`, and no token of a call
  is equal to it. An iteration of a repetition with a separator may match no tokens, as in
  rustc: `$($($a:ident)*),*` reads `,,` as three iterations. A metavariable is named as rustc
  reads names: `$r#x` is `$x`. If the metavariable names of a rule differ and one of them is
  not ASCII, the macro is not expanded, since the names may be the same in normal form C.
  A call names its macro as rustc reads names: `r#m` is `m`. Where the
  name of a definition differs from the call's and either one is not ASCII, the call is not
  expanded, since the names may be the same in normal form C. Calls inside an expansion (also
  of a macro that the expansion defines), a function body or an extern block are not expanded, and a
  `macro_rules!` defined in a function body is not used outside it. A `#[cfg]` on a `macro_rules!` is not evaluated: a call uses the last definition
  in scope before it, as for any other item whose `cfg` is not evaluated. A `#[cfg]` on a call
  is not evaluated either, and the attributes of a call are not part of its items: a change
  of them shows as a change of the call (`toplevel`) or of the body of the item that holds
  the call.
  The expansion is written as text and parsed again. Two tokens that come from different
  places (a binding, a token of the transcriber, a separator, two iterations) stay two
  tokens, as in rustc: where one text would lex in another way, a space goes between them
  (two words, a word and a quote or a `#`, `/` before `/` or `*`, a number and a `.`, which
  would be one name, a raw string, a comment or another number). Operators are not kept apart, since the parser gets them one
  character at a time, and code that compiles has the same items either way. The space after
  the last token of a binding in the call is written only before another binding, as between
  the tokens of `$($t)*`. So the layout of a call around its fragments is not part of the
  names and signatures of its items (`m!(a => 1)` and `m!(a=>1)` give the same ones); the
  layout inside a fragment is, as for written code.
- Other items made by macros are not listed. Items inside function bodies and other
  expressions, named fields and enum variants are recorded for `defs` only: `outline` and `item-diff` do not list
  them, because the enclosing item's hashes cover them. A macro call inside a
  `mod`, `impl` or `trait` is part of that item's body. "May now be macro-generated" is a hint
  from the same file only: a macro defined or called in another file does not set it.
- `defs` and `refs` skip the subtrees whose filters do not contain the name, but a common
  name such as `new` is in most subtrees, so those queries still read most outlines. About
  0.5% of the skipped checks are false positives, which cost a read but not a wrong answer.
  `symbols` matches substrings, so it cannot use the filters and reads every outline.
- The filters and the name records make a from-scratch store 43% larger (reth: 17.1 MB to
  24.4 MB). A rebuilt directory node reads the outlines of its unchanged files and the
  name records of its unchanged subdirectories, to rebuild its filters.

The contract for every command, on any input:

| Input | No limit | `ulimit -v` 128 MB to 2 GB | `ulimit -s` 256 KB |
| --- | --- | --- | --- |
| Normal code (0.7 MB) | correct output | correct output | correct output |
| Nesting 1000 deep (parentheses, blocks, `mod`s, paths, `else if`, `!`, `+`, method calls, generic arguments, macro calls, token trees read as code, `#!`, `;` after an operator, open `<`) | correct output | correct output | correct output |
| Nesting 10k, 100k or 1M deep, in the same shapes, or 1000 closures | one-line error | one-line error | one-line error |
| A local macro call that uses the step budget, or whose expansion nests 1000 deep | correct output | correct output | correct output |
| A macro call of 1M tokens or arguments (2 to 3 MB) | correct output | correct output, or one-line error | correct output |
| A 32 MB file, or an or-pattern of 100k alternatives | correct output | correct output, or one-line error | correct output |
| A file whose parse crashes the parser (as a shape that the nesting bound missed) | one-line error | one-line error | one-line error |
| A file 2048 directories deep | correct output | correct output | correct output |
| A file 20000 directories deep | one-line error | one-line error | one-line error |

A one-line error is one line on stderr that starts with `nanoanalyzer: `, and exit status 1.
Under `ulimit -v`, an input that needs more memory than the limit gives `out of memory`. No
cell may abort, crash, panic or hang; each takes less than 60 s in a release build.
`tests/matrix.rs` checks every cell (`cargo test --release --locked --test matrix --
--ignored`), except the crashing parser: no input is known to crash it, so the tests of
`tests/index.rs` forge the bound with a hook of test builds (`NANOANALYZER_TEST_FORGE_NESTING`).
macOS does not enforce `ulimit -v`, so that column runs on Linux only.

- `tests --coverage` trusts the suite run: a test that runs other code from run to run
  (time, randomness, the environment, files that a commit outside the crate changes), or a
  child process that clears its environment and so writes no profile, can run a changed
  function that the record says it did not. `bench/coverage/suite.py` leaves out a test
  whose own profile is missing, and the rule keeps every test the suite does not have. The
  record is of one build: other features, `cfg`s or toolchains are not checked.
- `tests` is static. It is not sound where code reaches a change through a name that no
  token holds: code that a procedural macro builds from strings rather than `quote!`
  tokens, `include!` of generated code, a test that reads a file by a computed path that
  names no part of the file's path, and a build script that reads files of other packages.
  `bench/impact/mutate.py` checks it against real test failures.
- An integration test that runs the package's binary selects every test of its target when
  the binary reaches a change: which test runs which path is not static. On ripgrep this
  keeps most commits near every test.
- A manifest change other than descriptive keys and `[workspace.dependencies]` still
  selects the package and its dependents, or every package for the workspace manifest.
- `impact` lists items, not crates: a change that only a whole-package rule covers shows no
  reached items.
- `context` counts 4 bytes as a token. Code in model tokenizers runs near 3 to 4 bytes a
  token, so a budget can hold up to about a third more real tokens than it says.
- The first `context` answer, the brief, lists at most 6 direct callers, 6 callees and 8
  tests, in rank order, one line each, and the target's signature without its body. It
  gathers every part as `all` does, so it takes the same time; only the answer is smaller.
- `context` lists the callees that `callees` resolves, with those of the functions declared
  in its body. For a call with no exact answer it lists possible callees by name: the
  repository's functions of that name, at most 4 and nearest file first, and none when there
  are more than 12. They come last, in the room that is left. A call through a trait names
  the trait's method, not the impl it runs.
- `mcp` serves one repository per process, one request at a time, and keeps its memory: a
  record cache of 256 MiB, the last 2 revisions with the tables their walks built, and the
  history's commits, what it learnt of each directory per commit, at most 1 MiB of raw
  trees and its last 256 answers. About 405 MB resident on reth.
- The history of a `context` walks the commits in the process, as `git log -- <path>`
  simplifies them, without the commit-graph: the first call of a session reads every
  commit back to the path's oldest change (axum and ripgrep: their first `context` takes
  about 110 and 85 ms, against 70 to 90 and 18 ms with one `git log` per call). Later calls read
  only the trees of directories that no walk read before.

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
- The semantic layer (milestone 2). [Resolved edges](#resolved-edges) cover the part that
  needs no build; inferred receiver types, generic bounds and macro expansion are open.

## Open questions

- Parser for the syntactic layer: the current slice uses `ra_ap_syntax`. nanorust's
  `crates/syntax` (already builds a crate table for token-neutral edits) is still an option.
- Whether this lives in nanoversion as more derived kinds, or as a separate service that reads
  nanoversion objects through its client.
