# Commands

```text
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
| `defs <rev> <name> [--from <path>]` | Items named `name` (it can be qualified, for example `net::Config`), ranked. A raw identifier matches with or without `r#`. If the `--from` file does not exist at `<rev>`, a warning goes to stderr and the ranking does not use it. Heuristic: see [design](design.md#limits). |
| `refs <rev> <ident>` | Files whose identifier set contains `ident`, then each line where it is an identifier token. Syntactic candidates, not resolved. |
| `item-diff <from> <to>` | Items added (`+`), removed (`-`) and changed (`~`), file-level code, and `use` edges, grouped by file. See [item-diff output](#item-diff-output). |

`--stats` prints the derivation work to stderr: blobs parsed and reused, symbol tree nodes built
and reused. For `item-diff` it also prints how many nodes and outlines the diff read.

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

## Store

The store is `$NANOANALYZER_STORE`, else `~/.nanoanalyzer/store`. Records are files named by
object id under `v<INDEX_VERSION>/{outline,symtree}/`. Each record is written to a temporary
file and renamed into place, so concurrent writers are safe. `INDEX_VERSION` names the encoding,
the parser and its version, and the parse edition. A change to any of them gives new keys, and
old records stop matching.
