#!/bin/bash
# usage: cost.sh <base bin> <new bin> <repo> <rounds>
# Alternating cold `index HEAD` runs of the two binaries, each with an empty store. Prints each
# run (wall, user, sys seconds; derivation counters; root) and the means.
set -u
base=$1; new=$2; repo=$3; n=$4; w=$(mktemp -d)
cat /proc/loadavg
for i in $(seq $n); do
  for b in base new; do
    bin=$base; [ $b = new ] && bin=$new
    rm -rf $w/s
    /usr/bin/time -f "%e %U %S %M" -o $w/t env NANOANALYZER_STORE=$w/s "$bin" -C "$repo" --stats index HEAD > $w/out 2> $w/err
    echo "$b $(cat $w/t) $(grep derive $w/err) $(head -c 12 $w/out)" | tee -a $w/all
  done
done
cat /proc/loadavg
awk '{r[$1]+=$2; u[$1]+=$3; s[$1]+=$4; m[$1]+=$5; c[$1]++} END {for (b in r) printf "%s mean wall %.3f user %.3f sys %.3f maxrss_kb %d (n=%d)\n", b, r[b]/c[b], u[b]/c[b], s[b]/c[b], m[b]/c[b], c[b]}' $w/all
rm -rf $w
