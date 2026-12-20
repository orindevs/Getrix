#!/bin/bash
# Phase 1 benchmarks: connection scaling on a per-connection-throttled
# server + aria2c comparison on identical conditions.
set -u
cd /home/user/getrix
W=/home/user/getrix-bench
mkdir -p "$W"
rm -f "$W/port.txt"
./target/debug/examples/serve --size-mb 64 --bps-kb 4096 --mode normal --port-file "$W/port.txt" > "$W/server.log" 2>&1 &
SRV=$!
trap 'kill $SRV 2>/dev/null' EXIT
for i in $(seq 1 100); do [ -s "$W/port.txt" ] && break; sleep 0.1; done
URL=$(tr -d '\n' < "$W/port.txt")
CLI=/home/user/getrix/target/debug/dm-cli
echo "server: $URL (64 MiB payload, 4 MiB/s per-connection throttle)"

bench() { # bench <label> <dir> <cmd...>
  local label="$1" d="$2"; shift 2
  mkdir -p "$d"
  local t0=$(date +%s.%N)
  "$@" >/dev/null 2>&1
  local rc=$?
  local t1=$(date +%s.%N)
  local el=$(python3 -c "print(f'{$t1-$t0:.2f}')")
  local h=$(sha256sum "$d/file.bin" 2>/dev/null | cut -d' ' -f1)
  echo "$label elapsed=${el}s rc=$rc sha256=${h:0:16}"
}

bench "getrix 1 conn " "$W/g1" $CLI get "$URL" --dest "$W/g1" --connections 1
bench "getrix 4 conn " "$W/g4" $CLI get "$URL" --dest "$W/g4" --connections 4
bench "getrix 8 conn " "$W/g8" $CLI get "$URL" --dest "$W/g8" --connections 8
bench "aria2c x1      " "$W/a1" aria2c -x1 -s1 -d "$W/a1" -o file.bin --file-allocation=none "$URL"
bench "aria2c x4      " "$W/a4" aria2c -x4 -s4 -d "$W/a4" -o file.bin --file-allocation=none "$URL"
