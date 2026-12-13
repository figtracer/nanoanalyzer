#!/bin/bash
# usage: arena.sh <bin-arena-1> <bin-default> <repo> <rounds>
# Alternates cold `index HEAD` runs (an empty store each) of the two binaries and prints, per run,
# wall, user and sys seconds, max RSS, and voluntary and involuntary context switches.
set -eu
a=$1; b=$2; repo=$3; rounds=$4; w=$(mktemp -d)
echo "load: $(cat /proc/loadavg); cpus: $(nproc)"
for i in $(seq 1 $rounds); do
  for v in arena1:$a default:$b; do
    name=${v%%:*}; bin=${v#*:}
    rm -rf $w/store
    NANOANALYZER_STORE=$w/store /usr/bin/time -f "%e %U %S %M %w %c" -o $w/t "$bin" -C "$repo" --stats index HEAD > $w/out 2> $w/err
    echo "$i $name wall,user,sys,maxrss_kb,vcsw,ivcsw: $(cat $w/t) root $(head -c 16 $w/out) $(grep -o 'blobs_parsed[^,]*' $w/err | head -1)"
  done
done
rm -rf $w
