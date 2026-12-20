#!/bin/bash
# Phase 5 follow-up benchmark (2026-12-06): getrix engine vs aria2c
# on the SAME throttled test server and file. aria2c runs with
# -x N -s N -k 1M and a low --min-split-size=1M so its split size
# matches the connection count instead of defaulting to 20M splits.
# Server: 64 MiB payload, 4 MiB/s per-connection throttle, so the
# theoretical floor is 64MiB / (4MiB/s * conns).
set -u
cd /home/user/getrix
W=/home/user/getrix-bench2
mkdir -p "$W"
rm -f "$W/port.txt"
./target/debug/examples/serve --size-mb 64 --bps-kb 4096 --mode normal --port-file "$W/port.txt" > "$W/server.log" 2>&1 &
SRV=$!
trap 'kill $SRV 2>/dev/null' EXIT
for i in $(seq 1 100); do [ -s "$W/port.txt" ] && break; sleep 0.1; done
URL=$(tr -d '\n' < "$W/port.txt")
CLI=/home/user/getrix/target/debug/dm-cli
echo "server: $URL (64 MiB payload, 4 MiB/s per-connection throttle)"
echo "aria2c: $(aria2c --version | head -1)"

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

for n in 1 4 8 16; do
  bench "getrix  x$n        " "$W/g$n" $CLI get "$URL" --dest "$W/g$n" --connections $n
done
for n in 1 4 8 16; do
  bench "aria2c  x$n k1M s1M " "$W/a$n" aria2c -x$n -s$n -k1M --min-split-size=1M -d "$W/a$n" -o file.bin --file-allocation=none "$URL"
done
