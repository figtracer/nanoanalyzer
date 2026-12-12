# Proofs: na-source

Scope: how nanoanalyzer reads git (`src/source.rs`), the store and its encoding
(`src/store.rs`, `src/codec.rs`), and the CLI's handling of repositories, revisions and
arguments (`src/main.rs`). Base: `origin/main` 4ca5269. Branch: `swarm/na-source`.

Every test is in `tests/source.rs`. To reproduce a finding, check out its test-only commit and
run its test, then do the same at the fix commit:

```sh
git checkout <commit>
cargo test --locked --test source <test> -- --exact
```

Use a target directory of your own (`CARGO_TARGET_DIR`): cargo can link another worktree's
build from a shared one. All results below come from a target directory used by this branch
only. All nine tests also fail when `tests/source.rs` of the last commit runs against the
base sources (`0 passed; 9 failed`).

## na-source-1: blobless clones fail when git gc runs during an on-demand fetch

**Defect.** In a blobless clone (`--filter=blob:none`), `git cat-file --batch` fetched each
missing blob on its own, one `git fetch` per blob. Each fetch runs `git maintenance run
--auto`, and after about 50 one-blob packs that starts a detached `git gc`. The gc repacks and
writes a commit-graph while cat-file keeps starting fetches. A fetch that runs during the gc
finds the commit in the new commit-graph, but its pack list is stale, and it dies with "in the
commit graph file but not in the object database". cat-file then dies, and nanoanalyzer
printed `object <id>: ` with an empty header. `git cat-file -t <blob>` run later works because
the gc has finished by then.

**Impact.** `bench/itemdiff/score.py --stateless <blobless clone>` failed at the fifth commit;
the bench workflow had to use a full clone. On reth, one fetch per blob is also about 1400
round trips for a cold index.

**Hypotheses.** Stdin inheritance: rejected; git gives the fetch its own stdin pipe
(`promisor-remote.c`), and the failure needs a gc (it never happened before "Auto packing").
Commit-graph and promisor negotiation inside a batch: the real cause is the gc started by the
fetches themselves, racing with the next fetch; it is not specific to `--batch`. One fetch per
blob is slow: true, and it is what starts the gc.

**Real-world reproduction** (fresh `git clone --filter=blob:none
https://github.com/paradigmxyz/stateless`, base binary):

```text
$ python3 bench/itemdiff/score.py --stateless <clone> -q
stateless-0949923d7f  truth    0  reported    0  ...
stateless-3d2fc174df  truth    9  reported    9  ...
stateless-6656347d53  truth    1  reported    1  ...
stateless-7df3897532  truth    3  reported    3  ...
nanoanalyzer index 8aa4a12d0f2613f5259fc3353f8b678a3730b3b6^ failed in <clone>:
fatal: You are attempting to fetch b7c14668085547113a2715979fc20300d26cdb3f, which is in the commit graph file but not in the object database.
...
fatal: could not fetch ea64b1d95a4b95a060b480bf259278b3168bffa2 from promisor remote
nanoanalyzer: object ea64b1d95a4b95a060b480bf259278b3168bffa2: 
```

After the failure the clone had one pack and a commit-graph (the gc had run), and a second run
of the scorer on the same clone passed.

**Tests.** `partial_clone_fetches_missing_blobs_in_one_fetch` uses a local promisor remote (a
`file://` bare repository with `uploadpack.allowFilter` and `uploadpack.allowAnySHA1InWant`).
Its upload-pack wrapper logs each fetch and runs `git gc` inside every fetch after the first.
That is the race above, put in the same place every time. The test asserts the same root digest
as a full clone, exactly one fetch per derived revision, that the README blob is not fetched,
and that no gc ran. `partial_clone_with_unreachable_remote_fails_clearly` moves the remote away
and asserts an error that names the remote.

Test-only commit 4cc6df1:

```text
test partial_clone_fetches_missing_blobs_in_one_fetch ... FAILED
Auto packing the repository for optimum performance.
See "git help gc" for manual housekeeping.
fatal: You are attempting to fetch d30fe3da0d5639d2ac23f63b74a17a59454067f1, which is in the commit graph file but not in the object database.
...
fatal: could not fetch b411d35e68ea6bbe2c0b0b54ab0e306419d0751d from promisor remote
nanoanalyzer: object b411d35e68ea6bbe2c0b0b54ab0e306419d0751d: 

test partial_clone_with_unreachable_remote_fails_clearly ... FAILED
fatal: '/var/folders/.../remote.git' does not appear to be a git repository
...
fatal: could not fetch ed8a676669c562884cab675e24b31cf4952eabe5 from promisor remote
nanoanalyzer: object ed8a676669c562884cab675e24b31cf4952eabe5: 
```

**Fix** 0c37bd0: before a derivation of a partial clone, `Index::derive` lists the `.rs` blobs
it will parse (under trees not in the store, outlines not in the store). `GitSource::prefetch`
asks `git rev-list --objects --missing=print <root tree>` which are missing (it never fetches)
and fetches those with one `git -c fetch.negotiationAlgorithm=noop fetch <remote> --no-tags
--no-write-fetch-head --recurse-submodules=no --filter=blob:none --no-auto-gc --stdin`, the
command git uses for on-demand fetches, without automatic maintenance. It tries the promisor
remotes in git's order; if all fail, the error names them and quotes git. Both tests pass:

```text
test partial_clone_fetches_missing_blobs_in_one_fetch ... ok
test partial_clone_with_unreachable_remote_fails_clearly ... ok
```

On a fresh GitHub blobless clone of stateless, `bench/itemdiff/score.py --check` and
`bench/queries/score.py --check` pass with the baseline counters (load average 1.4). The bench
workflow uses a blobless clone again.

**Complete because** nothing else in a run fetches: the only fetch is the prefetch, and it
does not start a gc. Cat-file's on-demand fetch stays as a fallback for anything not listed.
**Limits:** a gc started by another git command can still race with the prefetch. In a
treeless clone (`--filter=tree:0`) trees are still fetched one at a time (documented in
`docs/design.md`). Wall time on reth is not measured here (needs a quiet machine); the counter
is one fetch per derived revision instead of one per missing blob.

## na-source-2: a git cat-file that exits mid-run gives exit 0 or an empty error

**Defect.** If `git cat-file --batch` exits between requests, the next write fails with a
broken pipe. `main` treats any `BrokenPipe` as a closed stdout and exits 0, so the command
printed nothing and succeeded: a caller sees an empty, successful answer. If it exits before
answering, the error was `object <id>: ` with an empty header.

**Test.** `cat_file_exit_mid_run_is_an_error` puts a `git` shim first in `PATH` whose
`cat-file --batch` answers one request (or none) and exits.

Test-only commit 927ede5:

```text
test cat_file_exit_mid_run_is_an_error ... FAILED
answers 1: exit 0 with stdout ""
```

**Fix** d619645: a failed write or flush, end of file before a header, and a short body all
give `git cat-file exited while reading object <id>`, which is not a `BrokenPipe`. The test
passes for both shims.

**Complete because** every read and write of the cat-file pipes goes through `object`, and
each of its failure points maps to that error.

## na-source-3: replace objects leak into the shared store

**Defect.** `git replace X Y` makes `cat-file` return Y's content for X. The outline was stored
under X in the store that every repository shares (default `~/.nanoanalyzer/store`), so other
repositories read Y's items for X.

**Test.** `replace_objects_do_not_leak_into_the_store`: repositories `a` (with a replacement)
and `b` (without) share a store.

Test-only commit bc32735 (the assertion on `b`):

```text
assertion `left == right` failed
  left: "    1  pub fn fake()\n"
 right: "    1  pub fn real()\n"
```

**Fix** b478bf8: every git command runs with `GIT_NO_REPLACE_OBJECTS=1`. Passes.

**Complete because** all git commands are built by one function in `source.rs`. **Limit:** a
store written by an older binary in a repository with replacements keeps its records; the
`INDEX_VERSION` bump of na-source-4 starts a new store directory.

## na-source-4: tree entry names that are not UTF-8 collide and hide changes

**Defect.** The tree parser decoded names with `from_utf8_lossy`, so `n\xff.rs` and `n\xfe.rs`
were both `n\u{fffd}.rs`. Two files had one path, and `item-diff` missed a change to one of
them.

**Test.** `non_utf8_names_stay_distinct` builds the trees with `git mktree`.

Test-only commit 1c2eb8b:

```text
assertion `left == right` failed
  left: "# 0 files: 0 added, 0 removed, 0 changed items\n"
 right: "n\\xfe.rs (modified)\n  - fn b1  pub fn b1()\n  + fn b2  pub fn b2()\n# 1 files: 1 added, 1 removed, 0 changed items\n"
```

**Fix** bb6d488: each byte that is not UTF-8 is written as `\xNN`. `INDEX_VERSION` goes to 3,
because the nodes of such trees change. Passes.

**Limit** (in `docs/design.md`): such a name can clash with a UTF-8 name spelled the same way
(a literal `\xNN`) in the same directory.

## na-source-5: an argument that is not UTF-8 panics

**Defect.** `std::env::args` panics on an argument that is not UTF-8, so `outline HEAD
$'n\xff.rs'` or a `-C` path that is not UTF-8 crashed with exit 101.

**Test.** `non_utf8_arguments_do_not_panic`. Test-only commit 94889d5:

```text
thread 'main' panicked at .../library/std/src/env.rs:878:51:
called `Result::unwrap()` on an `Err` value: "n\xFF.rs"
```

**Fix** e02ff01: arguments are read with `args_os`. `-C` keeps the path as given, revisions go
to git as given, and other arguments use the `\xNN` spelling, so the path finds the file of
na-source-4. Passes.

## na-source-6: a wrong `-C` path reads as an unknown revision

**Defect.** For a `-C` path that is missing or not a repository, cat-file printed its own
`fatal:` line, then `rev-parse --quiet` failed and the error was "unknown revision `HEAD`".

**Test.** `wrong_repository_is_named_in_the_error`. Test-only commit 7f11779:

```text
assertion `left == right` failed: fatal: not a git repository (or any of the parent directories): .git
nanoanalyzer: unknown revision `HEAD`
  left: 2
 right: 1
```

**Fix** f0569d9: `GitSource::open` runs `git rev-parse --git-dir` first and reports
`<path>: <git's reason>`, for example `<path>: not a git repository (or any of the parent
directories): .git`. Passes.

## na-source-7: store errors do not name the path

**Defect.** A store that cannot be written gave `Permission denied (os error 13)`, with no
path, so the caller could not tell the store from the repository. A failed write also left its
temporary file behind.

**Test.** `store_errors_name_the_path`. Test-only commit ecc953a:

```text
nanoanalyzer: Permission denied (os error 13)
```

**Fix** d017bfb: `Store::get` and `Store::put` add the path and keep the error kind; a failed
temporary write removes the file. Passes.

## na-source-8: a damaged store record fails every later command

**Defect.** Records are renamed into place without an fsync, so a crash or power loss can
leave one empty or cut. Such a record failed every later command that read it, in every
repository that shares the store, with `truncated record` and no path, until the user deleted
it by hand.

**Test.** `damaged_store_records_are_derived_again` empties or halves every record of a store,
then runs `item-diff` and `outline` again. Test-only commit c76fc5d:

```text
nanoanalyzer: truncated record
```

**Fix** 64cf4eb: each record ends with the first 8 bytes of the BLAKE3 hash of its content.
`Store::get` reads a record whose check fails as missing, so the caller derives it again and
`put` replaces it. Digests are computed over the content without the check, so they do not
change. Passes. An fsync per record was rejected: about 2000 records for a cold reth index,
and `sync_all` on macOS is a full flush.

**Limit:** the check detects damage, not tampering. A damaged outline that `derive` reuses
only for its digest is caught too, because `get` checks every read.

## na-source-9: an empty `NANOANALYZER_STORE` writes the store into the current directory

**Defect.** `NANOANALYZER_STORE=` (what `NANOANALYZER_STORE=$UNSET` gives) made the store
root an empty path, so `v<INDEX_VERSION>/` was created in the current directory, often the
repository itself, which `git status` then shows.

**Test.** `empty_store_variable_means_the_default_store`. Test-only commit 236b06d:

```text
assertion `left == right` failed
  left: "?? v3-ra_ap_syntax-0.0.370-e2024/"
 right: ""
```

**Fix** 26bd96c: an empty value counts as unset. Passes.

## Rejected

- **Shallow clones:** `item-diff A^ A` with `A^` outside the shallow history fails with
  "unknown revision `HEAD~1`". The revision is not in the repository, and the message says so;
  git reports an unknown revision too.
- **Ambiguous refs:** with a tag and a branch both named `v2`, `v2` resolves to the tag, as in
  every git command (`rev-parse` order). Git semantics, not a defect.
- **Tags, `HEAD~3`, branch names with slashes, `HEAD@{0}`:** all resolve correctly. A revision
  that starts with `-` is safe (`--end-of-options`).
- **Submodules and symlinks:** gitlinks (160000) and symlinks (120000) are skipped by design,
  as `EntryKind` says. Added to the limits in `docs/design.md`.
- **SHA-256 repositories:** work (`git init --object-format=sha256`, `item-diff` checked).
  The tree parser takes the id length from the tree id, so 32-byte ids are read correctly.
- **Newline, tab and quotes in file names:** read correctly by the raw tree parser and escaped
  in JSON. The text output prints them raw; the text output is for people, JSON for tools.
- **Huge and binary `.rs` files:** a binary `.rs` file is parsed lossily without error. A huge
  blob is read into memory whole; not a defect for source files.
- **Concurrent processes sharing a store:** six concurrent `index` runs on stateless gave the
  same root digest and left no temporary files. Writes are a temporary file plus rename with a
  per-process name.
- **A store from an older `INDEX_VERSION`:** lives in its own `v<version>` directory and is
  never read. Old directories are not removed; a cleanup command would be a feature.
- **Zero-padded tree modes (`040000`):** entries with modes that git never writes are skipped.
  `git fsck` reports such trees as broken (`zeroPaddedFilemode`).
