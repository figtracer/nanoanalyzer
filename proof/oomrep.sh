#!/bin/bash
# usage: oomrep.sh <bin> <repo>: index HEAD under ulimit -v from 36 to 64 MB by 2 MB, 10 runs each,
# each with a fresh store. Prints the distinct outcomes per limit; more than one is nondeterminism.
set -u
bin=$1; repo=$2; w=$(mktemp -d); mixed=0
for mb in $(seq 36 2 64); do
  for i in $(seq 1 10); do
    rm -rf $w/s
    out=$( (ulimit -v $((mb*1024)); NANOANALYZER_STORE=$w/s exec "$bin" -C "$repo" index HEAD) 2>&1 ); code=$?
    echo "exit $code: $out"
  done | sort | uniq -c > $w/o
  n=$(wc -l < $w/o); [ $n -gt 1 ] && mixed=$((mixed+1))
  echo "${mb}M: $n distinct"; sed 's/^/    /' $w/o
done
echo "limits with more than one outcome: $mixed"
rm -rf $w
[ $mixed = 0 ]
