#!/bin/bash
# usage: oom.sh <bin> <repo>
# Runs `index HEAD` and `item-diff --format json HEAD~1 HEAD` under address-space limits from
# 64 MB to 1 GB. Each run must either succeed with a complete JSON object, or exit 1 with empty
# stdout and one line on stderr. Then each store left by a run under a limit is used without a
# limit: `index` must print the digest of a clean run, and item-diff the same JSON.
set -u
bin=$1; repo=$2; w=$(mktemp -d)
NANOANALYZER_STORE=$w/clean "$bin" -C "$repo" index HEAD > $w/clean.index
NANOANALYZER_STORE=$w/clean "$bin" -C "$repo" --format json item-diff HEAD~1 HEAD > $w/clean.diff
echo "clean index $(cat $w/clean.index); clean item-diff $(wc -c < $w/clean.diff) bytes"
bad=0; n=0
for kb in 65536 81920 98304 114688 131072 163840 196608 229376 262144 327680 393216 524288 655360 786432 1048576; do
  for cmd in index diff; do
    n=$((n+1)); s=$w/s-$kb-$cmd
    if [ $cmd = index ]; then args=(index HEAD); else args=(--format json item-diff HEAD~1 HEAD); fi
    (ulimit -v $kb; NANOANALYZER_STORE=$s exec "$bin" -C "$repo" "${args[@]}") > $w/out 2> $w/err
    code=$?
    lines=$(wc -l < $w/err | tr -d ' ')
    if [ $code = 0 ]; then
      if [ $cmd = diff ]; then python3 -c "import json,sys; json.load(open(sys.argv[1]))" $w/out || { echo "BAD json"; bad=$((bad+1)); }; fi
      verdict=ok
    elif [ $code = 1 ] && [ ! -s $w/out ] && [ "$lines" = 1 ]; then
      verdict="exit 1: $(cat $w/err)"
    else
      verdict="BAD exit $code, stdout $(wc -c < $w/out) bytes, stderr $lines lines: $(head -c 200 $w/err)"; bad=$((bad+1))
    fi
    tmp=$(find $s -name '.tmp-*' 2>/dev/null | wc -l | tr -d ' ')
    # The store a run under the limit left, used without a limit.
    if [ $cmd = index ]; then
      NANOANALYZER_STORE=$s "$bin" -C "$repo" index HEAD > $w/again 2>&1
      cmp -s $w/again $w/clean.index && again=same || { again="DIFFERENT: $(head -c 200 $w/again)"; bad=$((bad+1)); }
    else
      NANOANALYZER_STORE=$s "$bin" -C "$repo" --format json item-diff HEAD~1 HEAD > $w/again 2>&1
      python3 - $w/again $w/clean.diff <<'PY' && again=same || { again=DIFFERENT; bad=$((bad+1)); }
import json, sys
a, b = (json.load(open(p)) for p in sys.argv[1:3])
for d in (a, b):
    d.pop("stats", None)
sys.exit(a != b)
PY
    fi
    echo "$((kb / 1024))M $cmd: $verdict; tmp files $tmp; rerun without limit: $again"
  done
done
echo "runs $n, bad $bad"
rm -rf $w
[ $bad = 0 ]
