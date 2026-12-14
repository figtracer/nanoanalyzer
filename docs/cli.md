# Commands

```text
nanoanalyzer [-C <repo>] [--stats] [--macros] [--format text|json] [--budget N] <command> [args]
```

`--macros` (and the `macros` argument of the MCP tools) expands the calls of the
repository's `macro_rules!` where rustc's textual scope gives the macro for certain, so that
the items, modules, imports and calls that they write resolve. It is off by default: a cold
run takes longer and the store grows ([results](results.md#resolved-edges)).

`<rev>` is any git revision of the repository in `-C` (default: the current directory). Each
command except `item-diff` and the [resolved edge commands](#resolved-edges) first derives the
symbol tree of its revision. Only trees and blobs
that are not yet in the store are read and parsed. `item-diff` derives no symbol tree: it walks
the two git trees and parses only the `.rs` files that differ and are not in the store. In a partial clone, the missing `.rs` blobs that a command parses
are fetched from the promisor remote in one fetch. Revisions resolve through replace objects, as
in `git log`, but object contents are read without them.

| Command | Result |
| --- | --- |
| `index <rev>` | Root digest of the symbol tree. |
| `outline <rev> <path>` | Items of one file with line, nesting, signature and first doc line. |
| `symbols <rev> <query> [--limit N]` | Items whose name matches: exact, prefix, substring, then subsequence. Ignores case. |
| `defs <rev> <name> [--from <path>]` | Items, named fields and enum variants named `name` (it can be qualified, for example `net::Config`), ranked. Items inside function bodies count, with the function in their container. Within a rank, a field comes after the others when the name is qualified, and an item inside a body comes last. In a trait impl, both the type and the trait qualify, so `Default::default` finds `<Wrap as Default>::default`. `Self::name` finds associated items, first those of types the `--from` file implements. With `--from`, a name that the file imports with `use a::B as name` finds `B` where the import points. A raw identifier matches with or without `r#`. If the `--from` file does not exist at `<rev>`, a warning goes to stderr and the ranking does not use it. Heuristic: see [design](design.md#limits). |
| `refs <rev> <ident>` | Files whose identifier set contains `ident`, then each line where it is an identifier token. Syntactic candidates, not resolved. A qualified `Type::name` keeps the paths through `Type` (or `Self` inside its items), method calls and field accesses, and the definitions that `defs Type::name` finds, and drops other paths, other definitions and bare uses. Bare uses stay for a field, a variant, an item of a module (a file or an inline `mod`) or an item inside a function body, and every path stays when `Type` is a trait or `crate`, `self` or `super`. |
| `callers <rev> <item>` | The calls that resolve to each definition that `<item>` names, with the item around each call, then the sites with no exact answer and the reason: calls of that name, places that name the function as a value (`map(f)`), and operators that may call it. See [resolved edges](#resolved-edges). |
| `callees <rev> <item>` | Each call inside the item: resolved, external, or unknown with the reason. |
| `refs <rev> <item> --resolved` | As `callers`, for every path that names the item: calls, types, values and `use` leaves. |
| `defs <rev> <name> --at <path>:<line>[:<col>]` | What the name resolves to at that place. |
| `edges <rev>` | Every site with its resolution, one tab-separated line each: `path:line:col`, kind, name, outcome, the target's place, the target's path or the reason. For the scorer. |
| `item-diff <from> <to>` | Items added (`+`), removed (`-`) and changed (`~`), file-level code, and `use` edges, grouped by file. See [item-diff output](#item-diff-output). |
| `impact <from>..<to>` | The items that changed, and every item that can reach one, with its first step there, certain or possible. See [impact and tests](#impact-and-tests). |
| `tests <from>..<to>` | The tests that can reach a changed item, whole packages for changes that items do not show, a nextest filter and `cargo test` commands. |
| `swarm <base> [<ref>...] [--refs <pattern>]` | For each branch, the item-diff from its merge base with `<base>`; the items that two branches change; collisions; a merge order. `--refs` takes a `git for-each-ref` pattern, such as `'refs/heads/agent/*'`, and can repeat. See [swarm output](#swarm-output). |
| `context <rev> <target> [--part <part>]` | What an edit of an item needs. First a brief answer in `--budget` tokens (default 800): the target's signature, its first direct callers and callees as signatures, the names of the tests that reach it, and a line that counts the rest by part. `--part` gives one part in full (default budget 4000): `source`, `callers`, `callees` (with the types it names), `tests` (with their chains and coverage) or `history`; `all` is every part, ranked (default budget 8000). `<target>` is an item, `<path>:<line>`, or `<from>..<to>` for the items that a range changed. See [context](#context). |
| `mcp` | Serves the commands as tools of an MCP server over stdio. See [mcp](#mcp). |

`--stats` prints the derivation work to stderr: blobs parsed and reused, symbol tree nodes built
and reused. For `item-diff` it also prints how many git trees (`nodes read`) and outlines the
diff read. For the
other queries it prints how many symbol tree nodes, outlines and source blobs the query read.

With `NANOANALYZER_COUNTERS=1` in the environment, a command that succeeds also prints its I/O
to stderr, after the `--stats` lines:

```text
counters: store reads 18 (77262 bytes), misses 0, writes 0 (0 bytes); git objects read 7 (72684 bytes); parse processes 0
```

Store reads and writes count records and their bytes; a miss is a record that was not there.
Git objects are the trees and blobs read through `git cat-file`. Parse processes are the
children started to parse files: one for the first file, and one more after each that died.
`item-diff` prints a second line, `counters: rename candidates held N`: the most pairs of a
removed and an added file that it held at once to pair renamed files.
For the same store contents and arguments, every number is the same on every run, except
the parse processes: a cold derivation parses in one process per CPU, at most 8.

`--budget N` cuts the text output of any command to N tokens at a line, and ends it with one
line that starts with `# budget: cut`. A token is 4 bytes, rounded up: a deterministic
estimate, near what model tokenizers give for code. `context` cuts at its entries instead.

`--format json` prints one JSON object on one line for `index`, `defs`, `refs`, `callers`,
`callees`, `item-diff`, `swarm`, `impact`, `tests` and `context`.
See [JSON output](#json-output). Other commands reject it.

On an error, a command prints one line that starts with `nanoanalyzer: ` to stderr and exits
with status 1. A `.rs` file that nests deeper than the parser can take stops every command
that derives it, for example `nanoanalyzer: src/deep.rs:2: code nests too deeply to parse
(nesting 10009, limit 4096)`, and so does a file that crashes the parser, which runs in a
child process (`nanoanalyzer: src/x.rs: the parser overflowed its stack`), and directories
that nest deeper than 2048 levels. The limits are far above real code; see
[design](design.md#limits).

## Examples

On a clone of [runq](https://github.com/figtracer/runq):

```text
$ nanoanalyzer outline HEAD src/main.rs
    4  mod client
    5  mod daemon
    6  mod os
    7  mod wire
    9  use std::{ffi::OsString, io, os::unix::fs::DirBuilderExt, path::PathBuf}
   11  const HELP: &str
   28  fn main()
   39  fn run() -> io::Result<i32>
  ...
  219  mod tests
  222    fn validates_memory_units_and_overflow()
```

```text
$ nanoanalyzer item-diff HEAD~1 HEAD
src/lib.rs (modified)
  + fn b  pub fn b()
  ~ fn a [signature]  `pub fn a(x: u32)` -> `pub fn a(x: u64)`  :1
# 1 files: 1 added, 0 removed, 1 changed items
```

## Resolved edges

`callers`, `callees`, `refs --resolved`, `defs --at` and `edges` resolve paths without a build.
An answer is exact, or it is `unknown` with a reason; there is no guess. `<item>` is a name or
the end of a path: `run`, `Type::new`, `krate::module::run`. What resolves and what does not
is in [design](design.md#resolved-edges).

```text
$ nanoanalyzer callers HEAD helper
# exact: calls resolved through mod, use, pub use and declared receiver types
k::helper  (fn, src/lib.rs:4)
  src/lib.rs:3:43  k::S::area
  src/lib.rs:6:5  k::run
# unknown: 1 calls of that name have no exact answer
  src/lib.rs:9:13  macro arguments

$ nanoanalyzer callees HEAD run
# exact: each call is resolved, external, or unknown with the reason
k::run  (fn, src/lib.rs:5)
  6:5  helper  -> k::helper  (fn, src/lib.rs:4)
  7:7  .area  -> k::Shape::area  (fn, src/lib.rs:2)  [dispatch: 1 impls]
  8:7  .len  unknown: method call
  9:13  helper  unknown: macro arguments
```

Lines and columns start at 1; a column counts bytes. A caller line is the call's place and
the item around it. `[dispatch]` marks a call through a trait object or `impl Trait` that can
run this impl; `[impl]` marks, under a trait's function, a call of one of its impls. A
function of a trait impl is shown as `k::S::area (impl Shape)`. A place that names the
function without a call is listed as unknown with the reason `named as a value, not called`:
what calls the value is not followed. An operator is listed as unknown with the reason
`operator` for the trait function that it may call (`==` for `eq`). A call that names another
crate's item is not listed; `callers` and `refs --resolved` count those of the same name
(`external` in JSON).

These commands read the facts record of each `.rs` blob and the `Cargo.toml` files of the
revision. `--stats` prints `facts: parsed N, reused N`: after an edit to one file, one record
is parsed and written, and no other record.

## item-diff output

Each file starts with a header line, `<path> (modified)`, `(added)` or `(removed)`. A rename is
`<old> -> <new> (renamed)` for the same content, or `(renamed, N% items kept)` for a file moved
or split with edits. N is the share of the old file's item names that the new file has. A
removed file is paired with the added file that has the largest share, if it is at least 50%.
The lines under a renamed file are the diff between the old and the new file.

The lines under a header are:

| Line | Meaning |
| --- | --- |
| `+ fn name  <signature>` | Item added. |
| `- fn name  <signature>` | Item removed. `(may now be macro-generated)` follows it if the same file adds or changes a file-level macro call, or adds a macro definition and calls it at file level or adds or changes a module, impl or trait. |
| `... (from a macro call)` | The item is generated by a call of a `macro_rules!` defined in the same file. Its line is the call's. See [design](design.md#limits) for the macros that are expanded. |
| `> fn name [signature, attrs]  from <old path>  :line` | Item moved from another file with the same body, listed under the new file only. The brackets list what else changed, if anything. A signature change also shows the old and the new signature. |
| `~ fn name [signature, body, attrs]  :line` | Item changed. Items pair only within containers that paired, so an item moved to another impl of the same type, or to another `#[cfg]` variant of a module or trait, is removed and added. `attrs` covers the attributes and doc comments of the item, of its fields and variants, and the inner ones of a `mod`, `impl` or `trait`. A signature change also shows the old and the new signature. |
| `+ use path` / `- use path` | `use` edge added or removed in a modified or renamed file. |
| `~ use path [signature, attrs]  :line` | `use` edge kept in a modified or renamed file, with a new visibility (`signature`, which also shows the old and the new `use`) or new attributes or doc comments (`attrs`), such as `use a::B` that became `pub use a::B` or gained a `#[cfg]`. |
| `+ N use edges` / `- N use edges` | The `use` edges of an added or removed file, counted. |
| `+ toplevel <label>  :line` | File-level code added outside every item. The label is the text of an inner attribute or `extern crate`, `name!` for a macro call, the header of an extern block, `inner doc comments` or `other tokens`. |
| `- toplevel <label>  :line` / `~ toplevel <label>  :line` | File-level code removed or changed. |

Comments, whitespace, trailing commas before a closing bracket or the `>` of a generic list,
and the order of items do not count as changes. Neither do the braces rustfmt adds around a
match arm or closure body that holds only an expression (`=> { x }` is `=> x,`), the comma
that ends a match arm, or the `;` after a `return`, `break` or `continue` that ends a block,
outside macro arguments. The comma
of a one-element tuple, `(x,)`, does count. The last line counts files and changes; file-level changes count as items, and moved
items are counted when there are any. A modified file whose only changes moved to other files
is not listed.

## impact and tests

`impact` and `tests` take `<from>..<to>`, `<from> <to>`, `<a>...<b>` (from the merge base),
or `<from>` alone, which compares it with the working tree (tracked and untracked files that
are not ignored; the index and refs do not change).

```text
$ nanoanalyzer tests HEAD~1..HEAD
# tests HEAD~1..HEAD: 1 selected (1 certain, 0 possible), 0 whole packages
k  lib
  certain   tests::uses_a  src/lib.rs:9
      k::tests::uses_a -> k::a
run:
  cargo nextest run -E '(package(=k) & (kind(=lib) | kind(=proc-macro)) & (test(=tests::uses_a) | test(/^tests::uses_a::/)))'
  cargo test -p k --lib -- 'tests::uses_a'
```

The walk starts at the items that the item-diff changed, on both revisions, and goes
backward:

| Step | Level |
| --- | --- |
| A token that the resolver binds to the item. | certain |
| A token with no exact answer that has the item's name: an unknown site, a method with an unknown receiver, a name in macro tokens, an attribute string or a doc test. | possible |
| An item of a trait impl, from the types and traits that the impl header names. | possible |
| A macro call whose tokens name the item: it may generate code that uses it. | possible |
| An item of an impl or trait, from the impl or trait. | certain |

An item is certain when every step on its way is certain. Tests are `#[test]`, `#[bench]` and
any attribute macro that is not known to make no test (`#[tokio::test]`, `#[rstest]`), a
macro call that may declare tests (by its tokens or its definition), each `main` of an
integration test or bench without the harness, and documentation tests. A `main` of a binary
that is reached selects the package's integration tests.

Whole packages, with their dependents, are selected for what items do not show: a
`Cargo.toml` of a package, a build script or procedural macro that a change reaches, a
`#[cfg]` item whose attributes changed, file-level code, code that runs without being named
(`#[ctor]`, `#[global_allocator]`), and a macro that may declare items under names it does
not write (`paste!`, a macro of another crate) outside an impl. A `Cargo.lock` change selects
the packages whose locked dependencies changed; a workspace manifest change of
`[workspace.dependencies]` only, the packages that use those; keys that only describe a
package (`description`, `keywords`, `[package.metadata]`) select nothing. Any other change
of the workspace manifest, `.cargo/`, `.config/` and the toolchain file selects every
package.

A changed file that is not in a crate selects the units whose string literals name it, by
file name or by a directory below its package (`include_str!("data/x.txt")`,
`trybuild` cases under `tests/ui/`). A file that no string names selects nothing, except a
hidden file such as `.env` and a `.rs` file in no crate, which select their package. Inner
doc comments select the doc tests of their module; `#![doc(..)]` selects the package. Only
members of the root workspace are selected.

### `tests --coverage <rev>`

With the per-test coverage of the suite at `<rev>` (`coverage import <rev> --suite`), `tests`
drops a test only if all of these hold:

1. The suite has the test, by nextest's name `<binary id>$<test>`.
2. Every pick that selects it is possible, and its package is not selected whole.
3. Every change that reaches it is soft: a change of a function's body only, in a crate's
   code, where the function is not a `const fn` or generated, has no attribute macro or
   `#[no_mangle]`/startup attribute (nor does what holds it), holds no item but functions,
   and calls no macro that may implement a trait (another crate's unknown macro, or one with
   `impl` in its tokens). The walk runs again without the soft changes; what it reaches
   stays.
4. Coverage checks each soft change: the changed file's blob at `<from>` is the blob that the
   suite has at `<rev>` (else the coverage is stale for the file, and the change counts as not
   soft), its items are the same, and the function has an instrumented line. The test ran no
   line of the old function.
5. If `<rev>` is not `<from>`, the same holds for `<rev>..<from>`: the commits since the
   coverage may have changed what the test runs.

```text
$ nanoanalyzer tests HEAD~1..HEAD --coverage HEAD~1
# tests HEAD~1..HEAD: 2 selected (0 certain, 2 possible), 0 whole packages
...
coverage at HEAD~1: 1 of 2 tests that picks select dropped; the suite has 2
  checked    src/lib.rs: S::a
  kept     k$tests::calls_s: ran src/lib.rs: S::a
  dropped  k$tests::calls_t: ran none of the changed functions
run:
  cargo nextest run -E '... | (package(=k) & (kind(=lib) | kind(=proc-macro)) & test(/^tests::calls_t::/))'
  cargo test -p k --lib -- 'tests::calls_s'
```

The nextest filter leaves the dropped tests out of each pick (a pick of one dropped test
keeps only the tests under its name), so a test the suite does not have still runs. A pick of a module
names each dropped test under it. A `cargo test` name filter cannot leave a test out of a module, so only a
pick of one dropped test leaves the `cargo` commands. The rule assumes what the suite run
had: one process per test (nextest), the same features and build, tests whose path does
not depend on the run, and child processes that keep `LLVM_PROFILE_FILE`.

`impact --format json` has `changed` and `reached` (`item`, `kind`, `path`, `line`,
`certain`, `side`, `next`, `step`), `all` and `whole`. `tests --format json` has `tests`
(`package`, `target`, `select`: `all`, `under` or `test`, `name`, `certain`, `place`,
`reason`), `all`, `whole`, `nextest` and `cargo`. `--stats` prints the walk's counters: names
looked up, tokens, sites, edges, the marks and facts records parsed and reused, the test
functions known and selected, and `why`: for each cause, how many selected tests have it on
their chain (`exact` when none). With `--coverage`, each pick has `dropped` (test names), and
`coverage` has `rev`, `suite_tests`, `selected`, `dropped`, `changes` (`change`,
`since_coverage`, `unchecked`: why coverage cannot check it, or null) and `tests` (`test`,
`dropped`, `kept`: why it runs, or null); `nextest` and `cargo` leave the dropped tests out.

## swarm output

Each branch is `b<n>`, in the order given (refs from `--refs` follow, sorted). A ref named
twice, also as `x` and `refs/heads/x`, is one branch. A branch's
changes are the `item-diff` rows from its merge base with `<base>` to its head. An item is
named by its base-side place when it exists at the base, so an item of a renamed file, or one
moved to another file, still meets the other branches' edits at its old place.

```text
$ nanoanalyzer swarm main --refs 'refs/heads/agent/*'
# 4 branches, 4 with collisions
b0  d795b6dc3c  base 4424d89bb2  2 items  refs/heads/agent/body
b1  a47208ef89  base 4424d89bb2  1 items  refs/heads/agent/caller
b2  efb79028d8  base 4424d89bb2  1 items  refs/heads/agent/impl
b3  bc80a08993  base 4424d89bb2  1 items  refs/heads/agent/sig
items changed by two or more branches:
  ~b  .   .   ~s   fn parse  [61871dec89]  src/lib.rs:1
collisions:
  same item       b0 b3  fn parse  src/lib.rs:1
  same container  b0 b2  src/lib.rs Foo: fn Foo::a, fn Foo::b
  signature use   b3 b1  b3 changes fn parse; b1 names it in fn v  src/use.rs:3  (heuristic)
merge order: b3 b0 b1 b2
rebase b0 onto b3  [same_item]
rebase b1 onto b3  [semantic]
rebase b2 onto b0  [same_container]
```

The item lines show one cell per branch: `.` for no change, else the op (`+`, `-`, `~`, `>`
moved in, `<` moved out) and the first letters of the changed parts (`s`ignature, `b`ody,
`a`ttrs), then the item, its short id, and its base-side path and line. Here `body` edits
`parse` and `Foo::a`, `sig` changes the signature of `parse`, `caller` adds a call of `parse`,
and `impl` adds `Foo::b`.

| Collision | Meaning | Exact? |
| --- | --- | --- |
| `same item` | Both branches change, add or remove the same item, or add the same file; or one removes a file that the other changes. | Exact, by id |
| `same container` | Both change different items of one impl, trait or inline module. | Exact, by id |
| `same use group` | Both change `use` edges of one module. | Exact, by id |
| `same file` | Both change different items directly in one file's module. | Exact, by id |
| `signature use` | One branch changes or removes the signature of an item; the other adds or changes an item that names it. For an associated item, the other item must also name its type or trait, or sit in an impl of it. | Heuristic: names, not resolved |

The merge order puts first the branches that change a signature and collide, then the other
branches with collisions, then the disjoint ones, each in the order given. A signature change
lands before the branch that collides with it. A branch rebases onto each earlier branch it
collides with.

Item ids are `<crate dir>::<module path>::<container>::<name>#<kind>`, from the file path as
in `defs`, without generic arguments. The short id is the first 10 hex digits of the BLAKE3
hash of the long id. `digest` is the first 8 hex digits of the hash of the item's signature
and body on the branch (zero for a removed item), so two branches that make the same change
show the same digest.

## JSON output

Every object has `version` (the schema version, now 2), `command`, the arguments, and `stats`.
A change that removes or renames a field, or changes what a value means, increments `version`.
New fields can appear without a new version.

Version 2 changed `item-diff`. An item moved to another file with the same body, which version
1 listed as a `-` under the old file and a `+` under the new one, is now one change with `op`
`>` under the new file, and it no longer counts in `added` or `removed`. A modified file whose
only changes moved is not listed. Items that a local `macro_rules!` call generates are
compared like written items, so they are no longer listed as removed, and a new macro
definition sets `may_be_macro_generated` only if the file can call it. Other commands did not
change.

`stats` holds the derivation counters of the run: `blobs_parsed`, `blobs_reused`,
`nodes_built` and `nodes_reused`. For `item-diff` it also holds `nodes_read`, the git trees
that the diff read, and `outlines_read`. For `defs` and `refs` it also holds `nodes_read`, `outlines_read` and
`blobs_read`: the symbol tree nodes, outlines and source blobs that the query read. They are the same numbers that `--stats` prints, and they do not depend on
timing. For the same store contents and arguments, they are the same on every run.

An item has `kind` (`fn`, `struct`, `enum`, `union`, `trait`, `impl`, `type`, `const`,
`static`, `mod`, `macro_rules` or `macro`; in `defs` also `field` or `variant`), `name`, `qualified_name` (`container::name`) and
`container` (a list of segments). An impl's name starts with `impl`.

`swarm`: an item's `kind` is an item kind, `use`, `toplevel`, or `file` for a file added or
removed as a whole. `items` is the item-by-branch matrix, one entry per item that any branch touches,
sorted by id hash. `scope` is `file`, `item` or `use`. `collisions` have `class`
(`same_item`, `same_container` or `semantic`) and `heuristic` (true for `semantic`); the
scope of a `same_container` is the scope of `item_a`. `merge_order` lists branch numbers.
`stats` adds `blobs_read` (files read for the signature-use scan), `rows` and `mentions`.

```json
{"version":2,"command":"swarm","base":"main","refs":["x","y"],
 "branches":[{"branch":0,"name":"x","head":"<commit>","merge_base":"<commit>","items":1}],
 "items":[{"id":"3f2a1b0c9d","long_id":"crate::parse#fn","kind":"fn","name":"parse",
           "container":"crate","scope":"file","branches":[{"branch":0,"op":"~",
           "changed":["body"],"path":"src/lib.rs","line":1,"digest":"1a2b3c4d"}]}],
 "collisions":[{"class":"same_item","heuristic":false,"a":0,"b":1,"item_a":"3f2a1b0c9d",
                "item_b":"3f2a1b0c9d","path_a":"src/lib.rs","line_a":1,"path_b":"src/lib.rs","line_b":1}],
 "merge_order":[1,0],"rebases":[{"branch":0,"onto":1,"classes":["same_item"]}],"stats":{...}}
```

`index`:

```json
{"version":2,"command":"index","rev":"HEAD","root":"<hex digest>","stats":{...}}
```

`defs`: `from` is the `--from` path or `null`. `rank` is lower for better hits, and `reason`
is the text that the text output shows in brackets.

```json
{"version":2,"command":"defs","rev":"HEAD","name":"Config","from":null,
 "hits":[{"path":"src/a.rs","line":3,"kind":"struct","name":"Config","qualified_name":"Config",
          "container":[],"signature":"pub struct Config","rank":7,"reason":"name"}],
 "stats":{...}}
```

`refs`: one entry per file, with each line where the identifier is a token.

```json
{"version":2,"command":"refs","rev":"HEAD","ident":"Config",
 "files":[{"path":"src/a.rs","lines":[{"line":3,"text":"pub struct Config {"}]}],"stats":{...}}
```

`item-diff`: `files` and `changes` are in the order of the text output. `status` is `added`,
`removed`, `modified` or `renamed`. For a renamed file, `renamed_from` is the old path and
`kept` is the share of kept item names in percent, or `null` for the same content. Both are
`null` for other files. `use_edges` counts the `use` edges of an added or removed file. A `use`
change has `kind` `use`, `path`, `alias`, `glob`, `container`, `line` and `vis`, the visibility
(`"pub"`, `"pub(crate)"` or `""`); a `~` one also has `old_vis` and `changed`. `totals`
counts like the last line of the text output, with `moved` always present.

```json
{"version":2,"command":"item-diff","from":"HEAD~1","to":"HEAD",
 "files":[{"path":"src/lib.rs","status":"modified","renamed_from":null,"kept":null,
           "changes":[...],"use_edges":0}],
 "totals":{"files":1,"added":1,"removed":0,"changed":1,"moved":0},"stats":{...}}
```

Each change has `op` (`+`, `-`, `~`, or `>` for a move) and `kind`:

| `kind` | Other fields |
| --- | --- |
| an item kind, `op` `+` | the item fields, `signature`, `line`, `generated` |
| an item kind, `op` `-` | the item fields, `signature`, `line` (old file), `generated`, `may_be_macro_generated` |
| an item kind, `op` `~` | the item fields of the new item, `old_qualified_name`, `signature`, `old_signature`, `line`, `generated` (of the new item), `changed` (a subset of `["signature","body","attrs"]`, in that order) |
| an item kind, `op` `>` | the item fields of the new item, `from` (the old path of the file it left), `old_qualified_name`, `signature`, `old_signature`, `line`, `old_line`, `generated`, `changed` (a subset of `["signature","attrs"]`) |
| `use` | `path`, `alias` (or `null`), `glob`, `container`, `line` |
| `toplevel` | `label`, `line` (new file, old file for `-`) |

`callers`, `callees`, `refs --resolved` and `defs --at` have `exact` (`true`) and, in place of
the derivation numbers, `stats` with `facts_parsed` and `facts_reused`. `defs --at` has `at`
and `hits`; the others have `item` and `targets`, and `callers` and `refs --resolved` also
`unknown` and `external` (a count).

| Object | Fields |
| --- | --- |
| target | `item`, `trait` (the trait, for an item of a trait impl, or `null`), `kind`, `path`, `line`, `col`, and its `callers`, `refs` or `callees` |
| caller, ref | `path`, `line`, `col`, `from` (the item around it, or `null`), `via`: `call`, `method`, `dispatch`, `impl` or `path` |
| unknown | `path`, `line`, `col`, `reason` |
| callee, hit | `path`, `line`, `col`, `text` (callee) or `kind` (hit), and `outcome`: `resolved` or `dispatch` (with `target`, and for `dispatch` the `impls`), `crate` (with `crate`, its name), `external`, or `unknown` (with `reason`) |

```json
{"version":2,"command":"callers","rev":"HEAD","item":"helper","exact":true,
 "targets":[{"item":"k::helper","trait":null,"kind":"fn","path":"src/lib.rs","line":4,"col":4,
             "callers":[{"path":"src/lib.rs","line":6,"col":5,"from":"k::run","via":"call"}]}],
 "unknown":[{"path":"src/lib.rs","line":9,"col":13,"reason":"macro arguments"}],
 "external":0,"stats":{"facts_parsed":0,"facts_reused":1}}
```

## context

```text
$ nanoanalyzer context HEAD axum/src/extract/multipart.rs:240
# context HEAD brief: 1 targets, 7 entries (268 tokens) in a budget of 800; left out 718 entries (34002 tokens)
## MultipartError::from_multer  axum/src/extract/multipart.rs:240
fn from_multer(multer: multer::Error) -> Self
## callers
  axum::extract::multipart::Multipart::next_field  (fn, axum/src/extract/multipart.rs:108)  `pub async fn next_field(&mut self) -> Result<Option<Field<'_>>, MultipartError>`  names it as a value at 113:38
  axum::extract::multipart::Field::poll_next (impl Stream)  (fn, axum/src/extract/multipart.rs:138)  `fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>>`  names it as a value at 141:38
  axum::extract::multipart::Field::bytes  (fn, axum/src/extract/multipart.rs:175)  `pub async fn bytes(self) -> Result<Bytes, MultipartError>`  names it as a value at 179:38
  axum::extract::multipart::Field::text  (fn, axum/src/extract/multipart.rs:183)  `pub async fn text(self) -> Result<String, MultipartError>`  names it as a value at 184:57
  axum::extract::multipart::Field::chunk  (fn, axum/src/extract/multipart.rs:225)  `pub async fn chunk(&mut self) -> Result<Option<Bytes>, MultipartError>`  names it as a value at 229:38
## tests
  axum lib extract::multipart::tests::*  axum/src/extract/multipart.rs:370
# more: source 1, callers 520, tests 197; ask for a part with `part` (CLI `--part`): source, callers, callees, tests, history, all
```

The first answer is brief: the target's signature (not its body), its first 6 direct callers
and 6 callees as signatures with the places of the calls, and the first 8 tests that reach
it, one line each. The last line counts the entries that only a part gives, by part, and
names the parts. Ask for one with `--part` (MCP: `part`):

| Part | Holds |
| --- | --- |
| `source` | The target's source, whole (or its signature alone when it does not fit). |
| `callers` | Every caller with its calls, the farther callers of the walk of `tests` with the next step, then the possible callers. |
| `callees` | Every callee, the types the target names, then the possible callees. |
| `tests` | Every test that reaches the target with its chain, its coverage, then the possible tests. |
| `history` | The commits among the last 5 of the target's file that changed it. |
| `all` | Every part, ranked and cut as below. |

```text
$ nanoanalyzer --budget 300 context HEAD axum/src/extract/multipart.rs:240 --part all
# context HEAD: 1 targets, 5 entries (215 tokens) in a budget of 300; left out 719 entries (34105 tokens)
## MultipartError::from_multer  axum/src/extract/multipart.rs:240
    fn from_multer(multer: multer::Error) -> Self {
        Self { source: multer }
    }
## callers
  axum::extract::multipart::Multipart::next_field  (fn, axum/src/extract/multipart.rs:108)  `pub async fn next_field(&mut self) -> Result<Option<Field<'_>>, MultipartError>`  names it as a value at 113:38
  axum::extract::multipart::Field::poll_next (impl Stream)  (fn, axum/src/extract/multipart.rs:138)  `fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>>`  names it as a value at 141:38
  axum::extract::multipart::Field::bytes  (fn, axum/src/extract/multipart.rs:175)  `pub async fn bytes(self) -> Result<Bytes, MultipartError>`  names it as a value at 179:38
  axum::extract::multipart::Field::text  (fn, axum/src/extract/multipart.rs:183)  `pub async fn text(self) -> Result<String, MultipartError>`  names it as a value at 184:57
# left out: 10 callers, 1 tests, 511 possible callers, 197 possible tests; raise the budget for them
```

Each entry is whole: the source of a target (or its signature alone when the source does not
fit), one callee, type or caller with its signature and the places of the calls, one test
with the chain from it to the target, one commit. Entries rank certain before possible, then
by steps from the target, then by section: source, callees, types, callers, tests, coverage,
history.
The budget keeps entries in that order and skips one that does not fit; the last line counts
what it left out, by section. The same rules give the same entries on every run.

- Callees are those of `callees`, with the calls of the functions declared in the target's
  body. Possible callees, last, are the functions that a call with no exact answer may call:
  those of its name, at most 4 and nearest first, when the repository has at most 12.
- Callers are the exact callers of `callers`, and the functions that name the target as a
  value (`map(f)`); farther callers come from the walk of `tests`, up to 8 steps, with the
  next step on the way.
- Tests are the tests of `tests` for a change of the target's body, with their chains.
- Coverage is the target's line coverage from `coverage import`, if its blob has a record:
  lines run of those instrumented, and the tests that ran it.
- History is the commits among the last 5 of the target's file that changed the target,
  newest first, with the parts that changed, as `history` says them.
- Possible callers are the sites with no exact answer, and units up to 2 steps away that the
  walk reaches without an exact chain. A possible group of tests (`tests::*`) that holds a
  certain test ranks with that test.

JSON: `rev`, `target`, `part`, `budget`, `tokens`, `entries` (each with `section`,
`distance`, `item`, `path`, `line`, `tokens` and `text`), and `left_out` (`entries`,
`tokens`, and `sections`, the count per section; for the brief, what only a part gives).

## api

```text
$ nanoanalyzer api v0.10.5..v0.11.0          # itertools
itertools 0.10.5 -> 0.11.0: needs major; manifest bump major: enough
  major    method      itertools::Itertools::merge_join_by  generics-changed: 2 type parameters (2 required) -> 3 (3 required)
  major    enum        itertools::Position  generics-changed: 1 type parameters (1 required) -> 0 (0 required)
  major    variant     itertools::Position::First  struct-kind-changed: tuple -> unit
  major    method      itertools::Position::into_inner  removed: removed, renamed or hidden
  minor    method      itertools::EitherOrBoth::as_deref  added: added
```

For each library crate of both revisions: its public API, the paths that reach an item from
the crate root through `pub mod`, `pub use` (globs too) and visibility, with the associated
items, variants, fields, trait impls and derives of each public type. No build: the items are
read from the source of each revision, one record per blob. Each change has a class and the
rule that gives it:

| Rule | Class |
| --- | --- |
| `removed`: a public path is gone (renamed, hidden, made private, or a type it was under) | major |
| `kind-changed` (struct to enum, ...); to a type alias of the same name | major; unknown |
| `params-changed`, `receiver-changed` (`&mut self` to `&self` outside a trait is minor), `abi`, `async`, `unsafe-added`, `const-removed` | major |
| `generics-changed`: more required type or const parameters, fewer parameters, a lifetime of a type | major |
| `generics-defaulted`: a parameter with a default added to a type | minor |
| `bound-added` on a generic, a `where` or a trait (`Self: Trait`); `bound-removed`; both | major; minor; unknown |
| `trait-item-added` without a default: to an open trait / a sealed one / maybe sealed | major / minor / unknown |
| `trait-sealed`: a trait that users could implement no longer can | major |
| `field-added` to a struct or variant constructible by a literal; to a `#[non_exhaustive]` one | major; minor |
| `field-removed`, `struct-kind-changed` (named, tuple, unit), `non-exhaustive-added` | major |
| `variant-added` to an exhaustive enum; to a `#[non_exhaustive]` one | major; minor |
| `copy-added`: `Copy` implemented, so closures that moved the value now copy it | major |
| `repr` changed, `default-removed` of a trait item | major |
| `must-use-added`, `deprecated`, `added` (a new public path), `feature-added` | minor |
| `feature-removed`: a Cargo feature gone | major |
| A trait impl gone that a std blanket impl may give (`Into`, `ToString`, ...), an auto-trait impl gone (`Send`, `Sync`, ...), a re-export that does not resolve, a changed field or return type, a removal where a macro call of the module may declare the name | unknown |
| `macro-items`: a module whose macro calls declare items that are not read, and whose file changed | unknown |
| `unread`: public paths that do not resolve on either side (a macro in scope) | unknown |

A trait is sealed when a supertrait or a type named in a required method's signature is a
crate item with no public path, or a required item is `#[doc(hidden)]`. The verdict is the
largest certain class: `major`, `minor`, else `patch`. The manifest bump compares the two
`version`s: in `0.y.z` a `y` bump is major and a `z` bump minor, in `0.0.z` any bump is
major. `enough` if the bump is at least the verdict, `too small` if not.

JSON: `from`, `to`, `crates` (each `name`, `package`, `presence` (`both`, `added` or
`removed`), `old_version`, `new_version`, `needed`, `bumped`, `enough`, `unknown`, `items`
(public paths before and after), and `changes`, each `class`, `kind`, `path`, `rule` and
`detail`), and `stats`.

## history

```text
$ nanoanalyzer history HEAD Searcher::search_path          # ripgrep
# history HEAD: 1 items
## Searcher::search_path  crates/searcher/src/searcher/mod.rs:658
  fdd8510fdd 2020-02-17 [moved from grep-searcher/src/searcher/mod.rs] repo: move all source code in crates directory
  d9ca529356 2018-08-20 [added] libripgrep: initial commit introducing libripgrep  (Searcher::search_path in grep-searcher/src/searcher/mod.rs)
  (24 file commits read; the first commit reached)
```

The commits that changed an item, newest first, at most 50: what changed (`signature`,
`body`, `attrs`, as item-diff says them; a change of white space or comments only is none),
a rename in its file (an item of the same kind, container and body under another name), a
move from another file of the same commit, and its addition. The walk is that of
`git log -- <path>` on the item's file; at a rename or a move it goes on with the old name or
path from the commit's first parent. It reads at most 2000 commits of the item's files. The
date is the committer date. A line ends with the item's name and file when they differ from
the heading's.

With a commit-graph (`git commit-graph write --reachable --changed-paths`, or
`git config fetch.writeCommitGraph true`), the walk reads each commit's parents, tree and time
from it, and skips the trees of a commit whose changed-path filter says the path did not
change. It is not read in a shallow repository, with replace refs or grafts, or with
`core.commitGraph` off. `NANOANALYZER_COUNTERS=1` prints what the walk read:

```text
counters (history walk): commits from the commit-graph 2309, from objects 0; first-parent checks a changed-path filter answered 3958, could not 24
```

JSON: `rev`, `target`, `items`, each `name`, `path`, `line`, `complete`, `file_commits` and
`steps`, each `commit`, `date`, `subject`, `path`, `name`, `kind` (`changed`, `renamed`,
`moved` or `added`), `parts` and `from`.

## coverage

```text
$ cargo llvm-cov --workspace --lcov --output-path lcov.info
$ nanoanalyzer coverage import HEAD lcov.info
imported 41 files (41 blobs) at HEAD
$ nanoanalyzer coverage import HEAD t_a.info --test 'k$t_a'
$ nanoanalyzer coverage HEAD src/lib.rs
# coverage HEAD src/lib.rs (blob 3a5c09e1f2)
fn a  line 1  4/5 lines  partly covered  tests: k$t_a
fn b  line 8  0/3 lines  uncovered
```

`coverage import <rev> <report>...` reads lcov (`SF` and `DA` lines) or `llvm-cov export`
JSON (the line coverage of its segments, as llvm-cov's own lcov gives it), maps each file to a
`.rs` path of `<rev>` (under the repository root, else the one path that the report's path
ends with) and stores the counts by the file's blob. A file the tree does not have is listed.
With `--test <name>`, the report is that test's: the lines it ran are stored under its name.
Importing a name again replaces it; reports without a name add up.

Coverage holds for every revision where the file has the same blob: a commit that leaves the
file alone keeps it, one that changes the file has none for it until the next import.
`coverage <rev> <path>` gives each item the instrumented lines of its span (with the items in
it), those run, and the tests that ran one. `context` shows the target's, and `tests` ends
with the coverage at the old revision of each changed or removed item.

JSON (`coverage`): `rev`, `path`, `blob` (null without a record) and `items`, each `name`,
`kind`, `line`, `first`, `last`, `instrumented`, `covered` and `tests`, and `suite_tests` if a
suite was imported at `<rev>`.

`coverage import <rev> --suite <list>` imports the per-test coverage of a whole suite at once:
each line of `<list>` is `<binary id>$<test>\t<report>`. A report path must be under the
repository root or a path of the tree. Each blob gets one record: for each test that ran one
of its items, a bitset over the items. `bench/coverage/suite.py` makes the list: it runs
`cargo nextest run` with `-C instrument-coverage` and itself as the target runner, so each
test and the processes it starts write their profiles to a directory of the test, then
exports one lcov report per test with `llvm-cov` and imports them.

```text
$ python3 bench/coverage/suite.py --repo . --rev HEAD --work /tmp/cov
$ nanoanalyzer coverage import HEAD --suite /tmp/cov/suite.tsv
imported 3 tests at HEAD: 3 blobs, 6 test rows, 118 bytes stored from 1779 bytes of reports
```

## mcp

`nanoanalyzer -C <repo> mcp` serves MCP (protocol 2025-06-18, also 2025-03-26 and
2024-11-05) over stdio: one JSON-RPC 2.0 message per line in, one answer per line out, nothing
else on stdout. It answers `initialize`, `ping`, `tools/list` and `tools/call`; other methods
get `-32601`, calls before `initialize` get `-32002`, a line that is not JSON gets `-32700`,
and a batch or a message over 16 MiB gets `-32600`. Notifications get no answer.

The tools are the commands, with the same names (`item-diff` is `item_diff`) and the same
output: `context`, `defs`, `refs`, `callers`, `callees`, `outline`, `symbols`, `item_diff`,
`impact`, `tests`, `api`, `history` and `swarm`. Each takes `rev` (default `HEAD`) where the command does,
`format` (`text` or `json`) and `budget` (text only; default 8000 tokens). `context` also
takes `part`, as `--part`; its default budget is that of the part (800 for the brief). A
command that fails gives a result with `isError` and the error line.

One process serves one repository. It keeps the records it read in memory (256 MiB, all
dropped when full) and the last 2 revisions it loaded, so a second call on a revision reads
no record from disk and builds nothing again. With `NANOANALYZER_COUNTERS=1`, each call prints
its counters to stderr, and a second line:

```text
counters: cache hits 276 (8012345 bytes), held 1402 records (41000000 bytes), evictions 0; revisions loaded 1, reused 3; walks built the uses of 812 names, expanded 9120 units, looked at 30544 uses
```

Cache hits and evictions are this call's; records held, revisions loaded and reused, the
names whose uses the walks built, and the units and uses they looked at are totals since the
server started.

## Store

The store is `$NANOANALYZER_STORE`, else `~/.nanoanalyzer/store`. An empty
`NANOANALYZER_STORE` or `HOME` counts as unset. Records are files named by
object id under `v<INDEX_VERSION>/{outline,symtree,names,facts}/`. Each record is written to a temporary
file and renamed into place, so concurrent writers are safe. Each record ends with the first
8 bytes of the BLAKE3 hash of its content. A record that fails that check, such as one left
empty by a crash, is derived again and replaced. `INDEX_VERSION` names the encoding,
the token hashing rules, the parser and its version, and the parse edition. A change to any of them gives new keys, and
old records stop matching.
