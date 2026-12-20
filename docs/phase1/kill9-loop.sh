#!/usr/bin/env bash
# Crash-recovery acceptance: interrupt a transfer with durable completed
# ranges, then resume and verify 100 independent downloads. Linux/Unix only.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
cargo build -p dm-cli --bin dm-cli
cargo build -p dm-testkit --example serve
exec python3 "$ROOT/docs/phase1/kill9-loop.py" "$ROOT/target/debug/dm-cli" "$ROOT/target/debug/examples/serve"
