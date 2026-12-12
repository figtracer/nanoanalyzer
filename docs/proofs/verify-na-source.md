# Proofs: verify-na-source

Independent check of `swarm/na-source` (base `origin/main` 4ca5269, tip c22169f). Branch:
`swarm/verify-na-source`, on top of c22169f. Every test is in `tests/source.rs`. To reproduce a
finding, check out its test-only commit and run its test, then do the same at the fix commit:

```sh
git checkout <commit>
cargo test --locked --test source <test> -- --exact
```

All results below come from a target directory used by this branch only.

These findings supersede three statements in `docs/proofs/na-source.md`: the limit of
na-source-1 ("a gc started by another git command can still race with the prefetch"), the
limit of na-source-4 (a literal `\xNN` name can clash), and the rejection of zero-padded tree
modes.

The fixes of verify-na-source-4 and -7 change the symbol tree nodes of trees with such names
or modes. They need no `INDEX_VERSION` bump of their own if they merge with na-source's bump to
3, which `main` does not have yet.

## verify-na-source-1: a git gc run by another process during the prefetch fails the command

**Defect.** The prefetch of na-source-1 is one `git fetch` that starts no gc. But a `git gc`
from another process (scheduled `git maintenance`, an editor, a second checkout's fetch) can
still run while it does. The fetch then reads the new commit-graph with its old pack list and
dies with "in the commit graph file but not in the object database", so the command fails.

**Test.** `partial_clone_survives_a_gc_during_the_prefetch`: the upload-pack wrapper runs
`git gc` in the clone inside the (single) fetch.

Test-only commit edf616c:

```text
nanoanalyzer: cannot fetch 5 missing blobs from promisor remote `origin`: fatal: You are attempting to fetch 1e4b14cd1ecafcfbfbe2685723751f30f39ae0ce, which is in the commit graph file but not in the object database. ...
test result: FAILED. 0 passed; 1 failed
```

**Fix** 7e8cc8d: the prefetch runs `git -c core.commitGraph=false fetch ...`. Without the
graph, a commit lookup that misses rescans the packs. Passes (`1 passed`).

**Complete because** the failing lookup is the commit-graph lookup in fetch-pack, and the fix
turns off the graph for that one command. Checked by hand as well: with the gc started in the
background 10 to 50 ms before upload-pack serves, 2 of 5 runs failed with the graph on and 0 of 5 with it
off, and `git fsck --connectivity-only` passed after each.

## verify-na-source-2: `refs` in a partial clone fetches each blob on its own

**Defect.** `refs` reads the text of each file whose outline mentions the identifier. The
outlines can come from the store without the blobs being local, as when another clone of the
project shares the default store. Then git fetched each blob on its own from inside
`cat-file`: the slow path and the gc race of na-source-1. With the upload-pack wrapper of
na-source-1 (gc in every fetch after the first), the base of this branch fails:
`nanoanalyzer: git cat-file exited while reading object eac6596...`.

**Test.** `refs_in_a_partial_clone_fetches_its_blobs_in_one_fetch`: a full clone fills the
store, then `refs HEAD~1 shared` runs in the blobless clone. Test-only commit 2084c38:

```text
assertion `left == right` failed: one fetch for the five files
  left: 5
 right: 1
```

**Fix** 1087f6b: `query::refs` collects the matching files first, then calls
`ObjectSource::prefetch` with their blobs before it reads them. Passes.

## verify-na-source-3: damaged records in a partial clone are fetched one by one

**Defect.** The prefetch skips blobs whose outline record exists (`Store::contains` was
`is_file`). A damaged record (na-source-8) exists but reads as missing, so its blob was parsed
again without being prefetched, one fetch per blob.

**Test.** `damaged_records_in_a_partial_clone_are_prefetched`: a full clone fills the store,
every record is emptied, then `index HEAD~2` runs in the blobless clone. Test-only commit
9871c26:

```text
assertion `left == right` failed: one fetch for the five blobs
  left: 5
 right: 1
```

**Fix** b51c6a2: `Store::contains` is true only if `Store::get` returns the record. Passes.
It reads each record it checks; `derive` reads the same records again, and they are small.

## verify-na-source-4: a literal `\xNN` in a name collides with an escaped byte

**Defect.** The `\xNN` spelling of na-source-4 is not one-to-one: the UTF-8 name `n\xff.rs`
(a backslash, then `xff`) and the name with the byte 0xff are both `n\xff.rs`. `item-diff`
then missed a change to one of them, the defect of na-source-4 again.

**Test.** `escaped_names_do_not_collide_with_literal_backslashes`. Test-only commit a03ff82:

```text
assertion `left == right` failed
  left: "# 0 files: 0 added, 0 removed, 0 changed items\n"
 right: "n\\x5cxff.rs (modified)\n  - fn b1  pub fn b1()\n  + fn b2  pub fn b2()\n# 1 files: 1 added, 1 removed, 0 changed items\n"
```

**Fix** bd8a4e9: a backslash that is followed by `x` and two hex digits is written `\x5c`.
Then every `\xNN` in a spelled name is an escape, and decoding them gives the bytes back, so
the spelling is one-to-one. Only names that contain such text change. Passes.

## verify-na-source-5: an empty `HOME` writes the store into the current directory

**Defect.** The defect of na-source-9 through `HOME`: with `NANOANALYZER_STORE` unset and
`HOME=` (empty), the store was `.nanoanalyzer/store` in the current directory.

**Test.** `empty_home_does_not_put_the_store_in_the_current_directory`. Test-only commit
564eb86:

```text
assertion `left == right` failed
  left: "?? .nanoanalyzer/"
 right: ""
```

**Fix** cc36ada: an empty `HOME` counts as unset, which is the existing error `neither
NANOANALYZER_STORE nor HOME is set`. Passes.

## verify-na-source-6: a revision across `git replace --graft` is unknown

**Defect.** The fix of na-source-3 also ran `rev-parse` with `GIT_NO_REPLACE_OBJECTS=1`.
`git replace --graft` is how git stitches histories, and `git log` and `git diff` follow it.
After the fix, a revision across the graft became "unknown revision"; on the base it resolved.
Only object reads must ignore replacements: `rev-parse` only picks an id, and the content of
that id is read without them.

**Test.** `revisions_follow_replace_grafts`. Test-only commit 8198405:

```text
nanoanalyzer: unknown revision `HEAD~1`
test result: FAILED. 0 passed; 1 failed
```

**Fix** 19f26e3: `resolve_tree` runs `rev-parse` without `GIT_NO_REPLACE_OBJECTS`. `cat-file`,
`rev-list` and `fetch` keep it. Passes, and `replace_objects_do_not_leak_into_the_store` still
passes.

## verify-na-source-7: zero-padded and `100664` tree modes are skipped

**Defect.** The tree parser matched the mode text `40000`, `100644` or `100755` and skipped
every other entry. Git reads a mode by its file type bits (`canon_mode`): `040000` (written
by some old tools) is a directory and `100664` (written by early git) is a regular file.
`git ls-tree`, `checkout` and `diff` show both, and `git fsck` only warns about the first
(`warning ... zeroPaddedFilemode`) and says nothing about the second. Such files and whole
directories were silently left out of the index. The na-source rejection ("`git fsck` reports
such trees as broken") is wrong: it is a warning.

**Test.** `tree_modes_are_read_as_git_reads_them` writes such a tree with
`git hash-object -t tree --literally`. Test-only commit ede4351:

```text
nanoanalyzer: no .rs file `old.rs` at 5e0c70da3643a80c8fcff43171c4b8da85efc3f4
test result: FAILED. 0 passed; 1 failed
```

**Fix** c26c04f: the mode is parsed as octal and its type bits decide: `040000` is a tree,
`100000` a file, anything else (symlink, submodule) is skipped. A mode that is not octal is a
malformed tree, as in git. Passes.
