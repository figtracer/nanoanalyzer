#!/bin/bash
# usage: life.sh <bin> <base-bin> <reth>: lifecycle checks of the parse process on Linux.
set -u
bin=$1; base=$2; repo=$3; w=$(mktemp -d)
label() { if [ "$1" = "$base" ]; then echo base; else echo new; fi; }
echo "== /proc not mounted (tmpfs over /proc in a mount namespace)"
for b in "$base" "$bin"; do
  sudo unshare --mount sh -c "mount -t tmpfs none /proc && NANOANALYZER_STORE=$w/noproc-\$\$ '$b' -C '$repo' index HEAD; echo \"exit \$?\"" 2>&1 | sed "s|^|$(label $b): |"
done
echo "== binary deleted before the first parse (slow git rev-parse)"
mkdir -p $w/slow; printf '#!/bin/bash\ncase "$*" in *rev-parse*) sleep 1;; esac\nexec /usr/bin/git "$@"\n' > $w/slow/git; chmod +x $w/slow/git
cp "$bin" $w/na-copy
PATH=$w/slow:$PATH NANOANALYZER_STORE=$w/del $w/na-copy -C "$repo" index HEAD & p=$!
sleep 0.5; rm $w/na-copy; wait $p; echo "exit $? (binary deleted mid-run)"
NANOANALYZER_STORE=$w/clean "$bin" -C "$repo" index HEAD
echo "== binary replaced before the first parse"
cp "$bin" $w/na-copy
PATH=$w/slow:$PATH NANOANALYZER_STORE=$w/rep $w/na-copy -C "$repo" index HEAD & p=$!
sleep 0.5; cp /bin/true $w/t.tmp && mv $w/t.tmp $w/na-copy; wait $p; echo "exit $? (binary replaced mid-run)"
echo "== stdout closed early (| head -1)"
NANOANALYZER_STORE=$w/pipe "$bin" -C "$repo" item-diff HEAD~30 HEAD | head -1; echo "pipestatus ${PIPESTATUS[*]}"
sleep 0.5; echo "parse processes left: $(pgrep -fc __parse-worker)"
echo "== parent killed during a long parse"
python3 -c "
for i in range(400000): print(f'pub fn f{i}(x: u64) -> u64 {{ let a = x.wrapping_mul({i}) ^ (x >> 3); a + {i} }}')" > $w/big.rs
git init -q -b main $w/big && mkdir $w/big/src && cp $w/big.rs $w/big/src/x.rs && git -C $w/big add . && git -C $w/big -c user.name=t -c user.email=t@t commit -qm x
for b in "$base" "$bin"; do
 for sig in TERM KILL INT; do
  NANOANALYZER_STORE=$w/k-$RANDOM "$b" -C $w/big index HEAD >/dev/null 2>&1 & p=$!
  sleep 1; c=$(pgrep -P $p -f __parse-worker); kill -$sig $p; wait $p 2>/dev/null; t0=$(date +%s.%N)
  while [ -n "$c" ] && ps -o stat= -p $c 2>/dev/null | grep -qv Z; do sleep 0.02; done
  echo "$(label $b) SIG$sig: child ${c:-none} ran $(python3 -c "print(round($(date +%s.%N)-$t0,2))") s after the parent died"
 done
done
sudo rm -rf $w
