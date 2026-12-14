<div align="center">

# nanoanalyzer

**Rust code intelligence for agent swarms, derived from content-addressed trees.**

[Quick start](#quick-start) | [Results](docs/results.md) | [Commands](docs/cli.md) | [Design](docs/design.md) | [Benchmarking](docs/benchmarking.md)

</div>

---

nanoanalyzer answers outline, symbol, definition, reference and "what changed" queries at any
revision. It computes each file's index once per content and shares it between every revision,
branch and agent, so hundreds of agents on different revisions do not each need their own
rust-analyzer.

## Highlights

- `item-diff` lists the functions, types and imports added, removed or changed between two
  revisions, and says whether the signature, the body or the docs and attributes changed. It
  also reports file-level code, such as inner attributes and macro calls, and pairs files that
  were moved or split.
- `swarm` shows where N branches off one base change the same items, and a merge order. On
  928 pairs of concurrent reth PRs it flags 172 of the 173 pairs where git conflicts; 40
  branches take 0.4 s on a warm store ([results](docs/results.md#swarm)).
- `tests` selects the tests that can reach a change, with a nextest filter and `cargo test`
  commands; `impact` lists what reaches each changed item. On 72 commits and 84 mutants of
  ripgrep, axum, stateless and serde it missed none of 3442 failing tests, and saved 15% to
  73% of suite time; ripgrep's binary tests keep its selection near three quarters
  ([results](docs/results.md#impact-and-tests)).
- Cost follows the change: an edit to one file parses that file only and rebuilds only the
  directory nodes on its path. Unchanged subtrees are skipped by digest. `item-diff` parses
  only the files that differ, also from an empty store.
- An `item-diff` over a 50-file repository takes 0.08 s from an empty store
  ([results](docs/results.md)).
- Deterministic: any machine derives byte-identical records from the same content.
- Reads git objects today, behind a small trait that a
  [nanoversion](https://github.com/nanocodexyz/nanoversion) source can replace.

## Quick start

```sh
git clone https://github.com/figtracer/nanoanalyzer.git
cd nanoanalyzer
cargo build --release --locked
target/release/nanoanalyzer -C ../some-rust-repo --stats item-diff HEAD~3 HEAD
```

On a clone of [runq](https://github.com/figtracer/runq), the last command prints:

```text
src/os.rs (modified)
  + const ORIGINAL_NANO  const ORIGINAL_NANO: &str
  ~ fn configure_allocator [body]  :55
  ~ fn restore_workload_allocator [body]  :84
# 1 files: 1 added, 0 removed, 2 changed items
diff: nodes read 12, outlines read 2
derive: blobs parsed 2, reused 0; nodes built 0, reused 0
```

A comment-only edit in the same commits is not reported, because comments are not part of an
item's body or signature.

## Queries

```sh
nanoanalyzer outline HEAD src/main.rs        # items of one file, nested, with lines
nanoanalyzer symbols HEAD queue              # items whose name matches
nanoanalyzer defs HEAD Config --from src/a.rs   # definitions, ranked by use edges
nanoanalyzer refs HEAD Request               # files and lines that mention an identifier
nanoanalyzer callers HEAD Config::load       # resolved calls: exact, or unknown with the reason
nanoanalyzer callees HEAD run                # what an item calls
nanoanalyzer item-diff main HEAD             # what a branch changed, item by item
nanoanalyzer swarm main --refs 'refs/heads/agent/*'   # where branches collide, merge order
nanoanalyzer tests main..HEAD                # the tests a branch can break
nanoanalyzer context HEAD src/a.rs:40        # what an edit there needs: signatures and tests first
nanoanalyzer context HEAD src/a.rs:40 --part callers   # then one part in full
```

`<rev>` is any git revision. Results are stored under `$NANOANALYZER_STORE`, default
`~/.nanoanalyzer/store`, by object id. See [commands](docs/cli.md) for every option and the
output formats.

## Use from an agent (MCP)

`nanoanalyzer mcp` serves the commands as MCP tools over stdio, one process per repository.
For Claude Code:

```sh
claude mcp add nanoanalyzer -- /path/to/nanoanalyzer -C /path/to/repo mcp
```

For other clients, the usual server entry:

```json
{"mcpServers": {"nanoanalyzer": {"command": "/path/to/nanoanalyzer", "args": ["-C", "/path/to/repo", "mcp"]}}}
```

The `context` tool is the one to start with. Its first answer is brief (800 tokens at most by
default): the item's signature, its direct callers and callees as signatures, and the tests
that reach it, with a line that counts the rest. `part` gives one part in full: `source`,
`callers`, `callees`, `tests`, `history` or `all`. Every text answer is cut to `budget`
tokens (8000 by default) at whole lines or entries, and says what it left out. See
[mcp](docs/cli.md#mcp).

## What is exact and what is heuristic

| Answer | |
| --- | :---: |
| Items of a file: kind, name, nesting, signature, first doc line | Exact |
| `item-diff`: items added, removed, or changed in signature, body or docs and attributes | Exact, by name |
| Items with the same name, such as `#[cfg]` variants | Heuristic: matched by attributes and body, then by order |
| An impl whose generics change | Heuristic: matched by base type name |
| File-level inner attributes, `extern crate` and macro calls | Exact, by label |
| A file moved without changes | Shown as renamed |
| A file moved or split with edits | Heuristic: paired when the new file has at least half of the old file's item names |
| An item moved to another file with the same body | Shown as moved, with any signature or attribute change |
| A renamed item, or an item moved with a new body | Shown as removed plus added |
| `tests`: tests that can reach a change | Conservative: a name with no exact answer counts as a use |
| Items generated by a `macro_rules!` of the same file | Expanded for simple macros, then compared like written items |
| Items removed when other macro calls or macro definitions are added | Marked "may now be macro-generated" |
| `swarm`: two branches change the same item, container or `use` group | Exact, by id |
| `swarm`: a branch changes a signature that another branch's new code names | Heuristic: by name |
| `defs`: which item, field or variant a name refers to | Heuristic: `mod` and `use` edges, no re-exports or macros |
| `refs`: where an identifier is used | Name matches, not resolved; `Type::name` keeps paths through `Type` |
| `callers`, `callees`, `refs --resolved`, `defs --at` | Exact through `mod`, `use`, `pub use`, crate dependencies and declared receiver types; every other site is `unknown` with a reason, mostly method calls |
| Types, trait impls, hover | Not yet: semantic layer |
| Items inside function bodies | Found by `defs`, not listed by `outline` or `item-diff` |
| Items made by other macros | No |

See [design](docs/design.md) for the two layers, why this is not built on an existing indexer,
and what is open.

## Documentation

[Commands and store](docs/cli.md), [results](docs/results.md), [design](docs/design.md) and
[benchmarking](docs/benchmarking.md): the frozen-truth scorers for `item-diff`, `defs` and
`refs`, and the rules for measuring changes.

## License

[MIT](LICENSE). Parses with [rust-analyzer](https://github.com/rust-lang/rust-analyzer)'s
`ra_ap_syntax`.
