#!/usr/bin/env python3
"""Exercise actual mid-transfer SIGKILL and durable-sidecar resumption."""
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

cli, server = sys.argv[1:]
iterations = int(os.environ.get("GETRIX_KILL9_ITERATIONS", "100"))
if not 1 <= iterations <= 100:
    raise SystemExit("GETRIX_KILL9_ITERATIONS must be between 1 and 100")
with tempfile.TemporaryDirectory(prefix="getrix-kill9-") as tmp:
    root = Path(tmp)
    port = root / "port"
    # Two ranged connections and four leases leave pending work after the first lease;
    # throttling leaves time to observe the sidecar and send SIGKILL.
    srv = subprocess.Popen([server, "--size-mb", "16", "--bps-kb", "8192",
                            "--mode", "normal", "--port-file", str(port)],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 15
        while not port.exists() and time.monotonic() < deadline and srv.poll() is None:
            time.sleep(0.02)
        if not port.exists():
            raise RuntimeError("test server did not start")
        url = port.read_text().strip()
        refdir = root / "ref"
        refdir.mkdir()
        subprocess.run([cli, "get", url, "--dest", str(refdir), "--connections", "2"],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=60, check=True)
        reference = hashlib.sha256((refdir / "file.bin").read_bytes()).hexdigest()
        print(f"reference sha256: {reference}", flush=True)
        passed = resumed = killed = early = failed = 0
        for n in range(1, iterations + 1):
            d = root / str(n)
            d.mkdir()
            proc = subprocess.Popen([cli, "get", url, "--dest", str(d), "--connections", "2"],
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            sidecar = d / "file.bin.part.json"
            deadline = time.monotonic() + 30
            observed = False
            while time.monotonic() < deadline and proc.poll() is None:
                try:
                    state = json.loads(sidecar.read_text())
                    complete = sum(max(0, s["end"] - s["start"]) for s in state["completed"])
                    if 0 < complete < state["total"] and (d / "file.bin.part").exists():
                        observed = True
                        break
                except (OSError, ValueError, KeyError, TypeError):
                    pass
                time.sleep(0.005)
            if observed and proc.poll() is None:
                try:
                    os.kill(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            elif proc.poll() is None:
                proc.kill()
            code = proc.wait(timeout=10)
            if not observed or code != -signal.SIGKILL or (d / "file.bin").exists():
                early += 1
                failed += 1
                print(f"iteration {n}: no verified mid-transfer kill", flush=True)
                continue
            killed += 1
            result = subprocess.run([cli, "resume", url, "--dest", str(d), "--connections", "2"],
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=60)
            if result.returncode == 0:
                resumed += 1
            output = d / "file.bin"
            if (result.returncode == 0 and output.is_file()
                    and hashlib.sha256(output.read_bytes()).hexdigest() == reference
                    and not list(d.glob("*.part*"))):
                passed += 1
            else:
                failed += 1
                print(f"iteration {n}: resume/hash/cleanup failed", flush=True)
            for path in d.iterdir():
                path.unlink()
            d.rmdir()
        print(f"RESULT pass={passed}/{iterations} killed_mid_transfer={killed} resumed={resumed} "
              f"completed_before_kill_or_unverified={early} fail={failed}", flush=True)
        if failed or passed != iterations or resumed < min(95, iterations):
            raise SystemExit(1)
    finally:
        srv.terminate()
        try:
            srv.wait(timeout=5)
        except subprocess.TimeoutExpired:
            srv.kill()
            srv.wait()
