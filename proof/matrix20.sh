#!/bin/bash
# usage: matrix20.sh: runs the matrix 20 times (MATRIX_ENVS from the environment), compares the
# per-cell outcome lines (with their messages) across runs.
set -u
w=$(mktemp -d); bad=0
for i in $(seq 1 20); do
  timeout 3000 cargo test --release --locked --test matrix -- --ignored --nocapture > $w/out.$i 2> $w/err.$i; code=$?
  grep -E '^.+ / .+: (Ok|Err|Fail)' $w/err.$i | sed -E 's/out of memory \(allocating [0-9]+ bytes\)/out of memory (allocating N bytes)/' > $w/cells.$i
  echo "run $i: cargo test exit $code, $(wc -l < $w/cells.$i) cells, $(grep -c ': Ok$' $w/cells.$i) ok, $(grep -c ': Err' $w/cells.$i) err, $(grep -c ': Fail' $w/cells.$i) fail"
  [ $code = 0 ] || bad=$((bad+1))
  if [ $i -gt 1 ] && ! cmp -s $w/cells.1 $w/cells.$i; then echo "run $i differs from run 1:"; diff $w/cells.1 $w/cells.$i | head -20; bad=$((bad+1)); fi
done
echo "exact-message diffs (allocation sizes kept):"
for i in $(seq 2 20); do cmp -s <(grep -E '^.+ / .+: ' $w/err.1) <(grep -E '^.+ / .+: ' $w/err.$i) || echo "run $i: allocation sizes differ from run 1"; done
echo "bad $bad"
[ $bad = 0 ]
