# Results

Release build on Apple Silicon macOS. Times include starting `git cat-file`, which is most of
the warm time.

| Repository and query | Store | Work | Time |
| --- | --- | --- | --- |
| runq (5 `.rs` files), `symbols HEAD queue` | empty | 5 blobs parsed, 6 nodes built | 18.4 ms (median of 10) |
| runq, `symbols HEAD queue` | warm | 1 node lookup | 11.9 ms (median of 10) |
| runq, `item-diff HEAD~3 HEAD` | empty | diff read 4 nodes and 2 outlines | correct: 1 added, 2 changed in `src/os.rs`; a comment-only edit not reported |
| stateless (about 50 `.rs` files), `item-diff HEAD~2 HEAD` | empty | 54 blobs parsed, 64 nodes built; diff read 24 nodes and 11 outlines | 0.08 s |
| stateless, `defs HEAD StatelessTrie` | warm | | 0.016 s |

For comparison, a bare `git rev-parse` takes about 8 ms on the same machine.

## Cost follows the change

From the test suite (`tests/index.rs`): an edit to `a/b/c/d/deep.rs` parses 1 blob, builds 5
nodes (the root, `a`, `b`, `c` and `d`) and reuses 4 side subtrees and 5 blobs. Deriving the
same revision again is one lookup. The same blob at two paths, or in two commits, is parsed once.
Two derivations from empty stores give byte-identical records and the same root digest.
