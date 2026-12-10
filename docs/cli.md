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
| `defs <rev> <name> [--from <path>]` | Items named `name` (it can be qualified, for example `net::Config`), ranked. Heuristic: see [design](design.md#limits). |
| `refs <rev> <ident>` | Files whose identifier set contains `ident`, then each line where it is an identifier token. Syntactic candidates, not resolved. |
| `item-diff <from> <to>` | Items added (`+`), removed (`-`) and changed (`~`, with `signature`, `body` or `attrs`), and `use` edges added or removed, grouped by file. |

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

## Store

The store is `$NANOANALYZER_STORE`, else `~/.nanoanalyzer/store`. Records are files named by
object id under `v<INDEX_VERSION>/{outline,symtree}/`. Each record is written to a temporary
file and renamed into place, so concurrent writers are safe. `INDEX_VERSION` names the encoding,
the parser and its version, and the parse edition. A change to any of them gives new keys, and
old records stop matching.
