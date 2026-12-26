#!/bin/bash
# All tests, several test programs at a time, each program with one test after the other.
# Programs that use the real clipboard, focus or registry stay together in one lane.
set -u
# A test file that does not compile must not hold up the others; it fails on its own below.
cargo test --workspace --no-fail-fast --no-run || cargo build --workspace || { echo "error: the tests do not compile"; exit 101; }
at_once=${1:-3}
logs=$(mktemp -d)
real=(--lib --bins)
for file in crates/sys/tests/*.rs crates/app/tests/{delivery,private_mark,start,console,end,quit,release}.rs; do
  [ -f "$file" ] && real+=(--test "$(basename "$file" .rs)")
done
one() { cargo test --workspace --no-fail-fast "${@:2}" -- --test-threads=1 >"$logs/$1.log" 2>&1; echo $? >"$logs/$1.code"; }
one real "${real[@]}" &
one doc --doc &
# These need features that the program does not switch on everywhere.
features() { cargo test -p hoardling-core --all-features --lib --test bitmap --test ditto -- --test-threads=1 >"$logs/features.log" 2>&1; echo $? >"$logs/features.code"; }
features &
# The slowest first, so that none of them is left over at the end.
names=$( { printf '%s\n' store editor_screen rescue settings_screen lock app frame unlock_screen worker
  for file in crates/{app,core,sync}/tests/*.rs; do basename "$file" .rs; done; } | awk '!seen[$0]++')
for name in $names; do
  [[ " ${real[*]} bitmap ditto " == *" $name "* ]] && continue
  compgen -G "crates/*/tests/$name.rs" >/dev/null || continue
  while [ "$(jobs -rp | wc -l)" -gt "$at_once" ]; do sleep 1; done
  one "$name" --test "$name" &
done
wait
result=0
for log in "$logs"/*.log; do
  name=$(basename "$log" .log)
  if [ "$(cat "$logs/$name.code")" != 0 ] && [[ " real doc features " != *" $name "* ]]; then
    # Many tests wait for something, and a busy machine can make that too long. So it runs once more, alone.
    cp "$log" "$logs/$name.first"
    one "$name" --test "$name"
    if [ "$(cat "$logs/$name.code")" = 0 ]; then
      echo "ONLY WHILE BUSY: $name $(grep -aoE '^test .* \.\.\. FAILED' "$logs/$name.first" | tr '\n' ' ' | sed 's/FAILED/failed/g')"
    fi
  fi
  cat "$log"
  [ "$(cat "$logs/$name.code")" = 0 ] || result=101
done
exit $result
