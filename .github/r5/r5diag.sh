#!/usr/bin/env bash
# r5-na diagnostic: exit status and output of each command under `ulimit -v`, per binary.
# usage: r5diag.sh <label> <repo> <limits-file> <cmdset> <bin>...
#   cmdset "all": index HEAD, item-diff HEAD~10 HEAD, defs HEAD $DEFS, refs HEAD $REFS
#   cmdset "index": index HEAD only
set -u
label=$1 repo=$2 limits=$3 cmdset=$4
shift 4
W=$(mktemp -d)
declare -A ref
for bin in "$@"; do
  name=$(basename "$bin")
  for kb in unlimited $(cat "$limits"); do
    store=$(mktemp -d)
    line="$label $name $kb"
    if [ "$cmdset" = all ]; then cmds="index item-diff defs refs"; else cmds="index"; fi
    for c in $cmds; do
      case $c in
        index) set -- index HEAD ;;
        item-diff) set -- item-diff HEAD~10 HEAD ;;
        defs) set -- defs HEAD "$DEFS" ;;
        refs) set -- refs HEAD "$REFS" ;;
      esac
      NANOANALYZER_STORE=$store sh -c 'ulimit -c unlimited; ulimit -v "$0" && exec "$@"' "$kb" "$bin" -C "$repo" "$@" >"$W/out" 2>"$W/err"
      rc=$?
      core=$(ls -t /tmp/cores/core.* 2>/dev/null | head -1)
      if [ -n "$core" ]; then
        if [ "$rc" = 139 ] && [ "${gdbs:-0}" -lt 12 ] && command -v gdb >/dev/null; then
          gdbs=$(( ${gdbs:-0} + 1 ))
          gdb -batch -ex "info threads" -ex "thread apply all bt 12" "$bin" "$core" 2>/dev/null | grep -E '^#|^Thread|^\*|^  [0-9]' | head -60 | sed "s/^/GDB $label $name $kb $c: /"
        fi
        rm -f /tmp/cores/core.*
      fi
      h=$(sha1sum <"$W/out" | cut -c1-8)
      if [ "$kb" = unlimited ]; then ref[$name.$c]=$h; fi
      if [ "$rc" = 0 ] && [ "$h" = "${ref[$name.$c]}" ]; then
        line="$line $c=ok"
      else
        line="$line $c=rc$rc,$h[$(head -c 160 "$W/err" | tr '\n' '|')]"
      fi
    done
    rm -rf "$store"
    echo "$line"
  done
done
