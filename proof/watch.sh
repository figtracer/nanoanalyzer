#!/bin/bash
# usage: watch.sh <new-bin> <base-bin> <min-stack-bin> <repo>: attacks on the parent watch of the
# parse process (r9-na-1) on Linux. <base-bin> is f474d95 (no watch), <min-stack-bin> is the new
# code with the watch thread at the smallest stack that std gives (stack_size(1)).
set -u
new=$1; base=$2; minst=$3; repo=$4; w=$(mktemp -d); here=$(dirname "$0")
uname -m
python3 -c "
for i in range(400000): print(f'pub fn f{i}(x: u64) -> u64 {{ let a = x.wrapping_mul({i}) ^ (x >> 3); a + {i} }}')" > $w/big.rs
git init -q -b main $w/big && mkdir $w/big/src && cp $w/big.rs $w/big/src/x.rs && git -C $w/big add . && git -C $w/big -c user.name=t -c user.email=t@t commit -qm x
root() { NANOANALYZER_STORE=$w/s-$RANDOM$RANDOM "$@" -C "$repo" index HEAD 2>&1; echo "exit $?"; }

echo "== TLS and stack segments (glibc puts static TLS in each thread's stack)"
readelf -lW "$new" | grep -E 'TLS|GNU_STACK'
python3 - "$new" <<'PY'
import ctypes, sys
libc = ctypes.CDLL(None)
f = getattr(libc, "__pthread_get_minstack", None)
print("PTHREAD_STACK_MIN (sysconf _SC_THREAD_STACK_MIN):", libc.sysconf(75))
PY

echo "== reference root"
root "$new"

echo "== NANOANALYZER_PARSE_PARENT set by the user, for the command"
for v in 1 0 garbage 99999999 ""; do echo "value '$v': $(NANOANALYZER_PARSE_PARENT=$v root "$new" | tr '\n' ' ')"; done

echo "== which processes get NANOANALYZER_PARSE_PARENT (strace of every execve and fork)"
strace -f -qq -v -s 300 -e trace=execve,clone,clone3,fork,vfork -o $w/st env NANOANALYZER_STORE=$w/st-store "$new" -C "$repo" index HEAD > /dev/null
worker=$(grep -E 'execve\(.*__parse-worker' $w/st | awk '{print $1}')
echo "parse process pid $worker"
grep -E ' execve\(' $w/st | grep -v ENOENT | while read -r pid rest; do
  prog=$(echo "$rest" | sed -E 's/^execve\("([^"]*)", \[([^]]*)\].*/\1 [\2]/' | cut -c1-120)
  if echo "$rest" | grep -q NANOANALYZER_PARSE_PARENT; then e="has it"; else e="has not"; fi
  echo "execve pid $pid: $prog: env $e"
done | sort -u -k4
echo "forks by the parse process (threads have CLONE_THREAD):"
grep -E "^$worker +(clone|clone3|fork|vfork)" $w/st | sed -E 's/(flags=[A-Z_|]*).*/\1/' | sort | uniq -c
echo "processes started by the parse process: $(grep -cE "^$worker +(clone|clone3|fork|vfork)\(" $w/st | head -1) clone calls, $(grep -E "^$worker +(clone|clone3)\(" $w/st | grep -vc CLONE_THREAD) without CLONE_THREAD"

echo "== subreaper"
for b in "$base" "$new" "$minst"; do
  l=new; [ "$b" = "$base" ] && l=base; [ "$b" = "$minst" ] && l=min-stack
  python3 "$here/subreaper.py" $l "$b" $w/big "$repo"
done

echo "== pid namespace: the command is pid 1 (unshare -pf --mount-proc)"
for b in "$base" "$new" "$minst"; do
  echo "$(basename $(dirname $(dirname $b))): $(sudo unshare -pf --mount-proc env NANOANALYZER_STORE=$w/ns-$RANDOM "$b" -C "$repo" index HEAD 2>&1; echo "exit $?")" | tr '\n' ' '; echo
done
echo "== pid namespace: a shell is pid 1, the command pid 2, killed 1 s into a parse"
for b in "$base" "$new" "$minst"; do
  sudo unshare -pf --mount-proc bash -c '
    NANOANALYZER_STORE='$w'/nk-$RANDOM "'$b'" -C '$w'/big index HEAD >/dev/null 2>&1 & p=$!
    for i in $(seq 1 500); do c=$(pgrep -P $p -f __parse-worker) && break; sleep 0.02; done
    sleep 1; kill -KILL $p; wait $p 2>/dev/null; t0=$(date +%s.%N); pp=$(ps -o ppid= -p $c)
    while ps -o stat= -p $c 2>/dev/null | grep -qv Z; do sleep 0.02; done
    echo "ns shell $$, command $p killed, parse process $c reparented to $pp, ended $(python3 -c "print(round($(date +%s.%N)-$t0,2))") s later"' | sed "s|^|$b: |"
done
echo "== pid namespace without a fork (unshare -p): the command is outside, its children inside"
for b in "$base" "$new"; do
  echo "$b: $(sudo unshare -p env NANOANALYZER_STORE=$w/nf-$RANDOM "$b" -C "$repo" index HEAD 2>&1; echo "exit $?")" | tr '\n' ' '; echo
done
sudo rm -rf $w
