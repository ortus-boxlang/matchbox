#!/bin/bash
# Callgrind instruction count (Ir) and median wall time of 5 runs for each program given.
# Usage: measure.sh <program> [<program> ...]
# A program is a native binary (matchbox --target native ...) or a quoted command such as "matchbox classes.bxs".
set -e
for program in "$@"; do
  ir=$(valgrind --tool=callgrind --callgrind-out-file=/dev/null $program 2>&1 >/dev/null | grep -o "refs: *[0-9,]*" | tr -d ' ,' | cut -d: -f2)
  $program >/dev/null
  times=()
  for i in 1 2 3 4 5; do
    t0=$(date +%s%N); $program >/dev/null; t1=$(date +%s%N)
    times+=($(( (t1 - t0) / 1000 )))
  done
  median=$(printf "%s\n" "${times[@]}" | sort -n | sed -n 3p)
  echo "$program Ir=$ir wall_median_us=$median runs_us=${times[*]}"
done
