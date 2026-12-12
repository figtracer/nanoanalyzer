# Commands

```text
nanoanalyzer [-C <repo>] [--stats] [--format text|json] <command> [args]
```

`<rev>` is any git revision of the repository in `-C` (default: the current directory). Each
command first derives the symbol tree of its revisions. Only trees and blobs that are not yet in
the store are read and parsed. In a partial clone, the missing `.rs` blobs that a command parses
are fetched from the promisor remote in one fetch. Revisions resolve through replace objects, as
in `git log`, but object contents are read without them.

| Command | Result |
| --- | --- |
| `index <rev>` | Root digest of the symbol tree. |
| `outline <rev> <path>` | Items of one file with line, nesting, signature and first doc line. |
| `symbols <rev> <query> [--limit N]` | Items whose name matches: exact, prefix, substring, then subsequence. Ignores case. |
| `defs <rev> <name> [--from <path>]` | Items, named fields and enum variants named `name` (it can be qualified, for example `net::Config`), ranked. Items inside function bodies count, with the function in their container. Within a rank, a field comes after the others when the name is qualified, and an item inside a body comes last. In a trait impl, both the type and the trait qualify, so `Default::default` finds `<Wrap as Default>::default`. `Self::name` finds associated items, first those of types the `--from` file implements. With `--from`, a name that the file imports with `use a::B as name` finds `B` where the import points. A raw identifier matches with or without `r#`. If the `--from` file does not exist at `<rev>`, a warning goes to stderr and the ranking does not use it. Heuristic: see [design](design.md#limits). |
| `refs <rev> <ident>` | Files whose identifier set contains `ident`, then each line where it is an identifier token. Syntactic candidates, not resolved. A qualified `Type::name` keeps the paths through `Type` (or `Self` inside its items), method calls and field accesses, and the definitions that `defs Type::name` finds, and drops other paths, other definitions and bare uses. Bare uses stay for a field, a variant, an item of a module (a file or an inline `mod`) or an item inside a function body, and every path stays when `Type` is a trait or `crate`, `self` or `super`. |
| `item-diff <from> <to>` | Items added (`+`), removed (`-`) and changed (`~`), file-level code, and `use` edges, grouped by file. See [item-diff output](#item-diff-output). |

`--stats` prints the derivation work to stderr: blobs parsed and reused, symbol tree nodes built
and reused. For `item-diff` it also prints how many nodes and outlines the diff read. For the
other queries it prints how many symbol tree nodes, outlines and source blobs the query read.

`--format json` prints one JSON object on one line for `index`, `defs`, `refs` and `item-diff`.
See [JSON output](#json-output). Other commands reject it.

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
| `- fn name  <signature>` | Item removed. `(may now be macro-generated)` follows it if the same file adds a macro definition, or adds or changes a file-level macro call. |
| `~ fn name [signature, body, attrs]  :line` | Item changed. `attrs` covers the attributes and doc comments of the item, of its fields and variants, and the inner ones of a `mod`, `impl` or `trait`. A signature change also shows the old and the new signature. |
| `+ use path` / `- use path` | `use` edge added or removed in a modified or renamed file. |
| `+ N use edges` / `- N use edges` | The `use` edges of an added or removed file, counted. |
| `+ toplevel <label>  :line` | File-level code added outside every item. The label is the text of an inner attribute or `extern crate`, `name!` for a macro call, the header of an extern block, `inner doc comments` or `other tokens`. |
| `- toplevel <label>  :line` / `~ toplevel <label>  :line` | File-level code removed or changed. |

Comments, whitespace, trailing commas before a closing bracket, and the order of items do not
count as changes. The last line counts files and changes; file-level changes count as items.

## JSON output

Every object has `version` (the schema version, now 1), `command`, the arguments, and `stats`.
A change that removes or renames a field, or changes what a value means, increments `version`.
New fields can appear without a new version.

`stats` holds the derivation counters of the run: `blobs_parsed`, `blobs_reused`,
`nodes_built` and `nodes_reused`. For `item-diff` it also holds `nodes_read` and
`outlines_read`. For `defs` and `refs` it also holds `nodes_read`, `outlines_read` and
`blobs_read`: the symbol tree nodes, outlines and source blobs that the query read. They are the same numbers that `--stats` prints, and they do not depend on
timing. For the same store contents and arguments, they are the same on every run.

An item has `kind` (`fn`, `struct`, `enum`, `union`, `trait`, `impl`, `type`, `const`,
`static`, `mod`, `macro_rules` or `macro`; in `defs` also `field` or `variant`), `name`, `qualified_name` (`container::name`) and
`container` (a list of segments). An impl's name starts with `impl`.

`index`:

```json
{"version":1,"command":"index","rev":"HEAD","root":"<hex digest>","stats":{...}}
```

`defs`: `from` is the `--from` path or `null`. `rank` is lower for better hits, and `reason`
is the text that the text output shows in brackets.

```json
{"version":1,"command":"defs","rev":"HEAD","name":"Config","from":null,
 "hits":[{"path":"src/a.rs","line":3,"kind":"struct","name":"Config","qualified_name":"Config",
          "container":[],"signature":"pub struct Config","rank":7,"reason":"name"}],
 "stats":{...}}
```

`refs`: one entry per file, with each line where the identifier is a token.

```json
{"version":1,"command":"refs","rev":"HEAD","ident":"Config",
 "files":[{"path":"src/a.rs","lines":[{"line":3,"text":"pub struct Config {"}]}],"stats":{...}}
```

`item-diff`: `files` and `changes` are in the order of the text output. `status` is `added`,
`removed`, `modified` or `renamed`. For a renamed file, `renamed_from` is the old path and
`kept` is the share of kept item names in percent, or `null` for the same content. Both are
`null` for other files. `use_edges` counts the `use` edges of an added or removed file. `totals`
counts like the last line of the text output.

```json
{"version":1,"command":"item-diff","from":"HEAD~1","to":"HEAD",
 "files":[{"path":"src/lib.rs","status":"modified","renamed_from":null,"kept":null,
           "changes":[...],"use_edges":0}],
 "totals":{"files":1,"added":1,"removed":0,"changed":1},"stats":{...}}
```

Each change has `op` (`+`, `-` or `~`) and `kind`:

| `kind` | Other fields |
| --- | --- |
| an item kind, `op` `+` | the item fields, `signature`, `line` |
| an item kind, `op` `-` | the item fields, `signature`, `line` (old file), `may_be_macro_generated` |
| an item kind, `op` `~` | the item fields of the new item, `old_qualified_name`, `signature`, `old_signature`, `line`, `changed` (a subset of `["signature","body","attrs"]`, in that order) |
| `use` | `path`, `alias` (or `null`), `glob`, `container`, `line` |
| `toplevel` | `label`, `line` (new file, old file for `-`) |

## Store

The store is `$NANOANALYZER_STORE`, else `~/.nanoanalyzer/store`. An empty
`NANOANALYZER_STORE` or `HOME` counts as unset. Records are files named by
object id under `v<INDEX_VERSION>/{outline,symtree,names}/`. Each record is written to a temporary
file and renamed into place, so concurrent writers are safe. Each record ends with the first
8 bytes of the BLAKE3 hash of its content. A record that fails that check, such as one left
empty by a crash, is derived again and replaced. `INDEX_VERSION` names the encoding,
the parser and its version, and the parse edition. A change to any of them gives new keys, and
old records stop matching.
