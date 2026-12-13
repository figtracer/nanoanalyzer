#!/bin/bash
# usage: rep20.sh <bin> <repo>: 20 cold runs of index and json item-diff HEAD~30 HEAD; distinct outputs.
set -u
bin=$1; repo=$2; w=$(mktemp -d)
for i in $(seq 1 20); do
  rm -rf $w/s; a=$(NANOANALYZER_STORE=$w/s "$bin" -C "$repo" --stats index HEAD 2>&1; echo "exit $?")
  rm -rf $w/s; b=$(NANOANALYZER_STORE=$w/s "$bin" -C "$repo" --stats --format json item-diff HEAD~30 HEAD 2>&1; echo "exit $?")
  echo "$(echo "$a" | md5sum | cut -c1-12) $(echo "$b" | md5sum | cut -c1-12) $(echo "$a" | head -1) $(echo "$b" | wc -c)"
done | sort | uniq -c
rm -rf $w
