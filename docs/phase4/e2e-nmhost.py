#!/usr/bin/env python3
"""Phase 4 E2E harness: real dm-nmhost <-> real loopback API <-> engine.

Drives the native-messaging wire format exactly as the browser
extensions do (framed envelopes over stdio), against:
  * the standalone `api_server` example (real dm-api + engine + store)
  * a cookie-gated HTTP file server (403 without `Cookie: session=ok`)

Cases:
  1. hello -> hello_ack with features
  2. add_download with forwarded Cookie completes; bytes exact
  3. takeover round-trip (add_download ack) under 500ms once warm
  4. app killed -> nmhost auto-starts it via GETRIX_APP_BIN -> hello_ack
  5. no app + no binary -> typed app_unreachable (retryable)
  6. protocol v99 -> typed unsupported_version

Browser-side timing (downloads.onCreated -> cancel) needs a real
browser and is covered at desktop sign-off, like the Phase 3 gates.

Usage: python3 docs/phase4/e2e-nmhost.py [--skip-build]
Exit code 0 = all pass.
"""

import http.server
import json
import os
import struct
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
NMHOST = os.path.join(ROOT, "target/debug/dm-nmhost")
API_SERVER = os.path.join(ROOT, "target/debug/examples/api_server")
PAYLOAD = b"x" * 65_536

results = []


def check(name, ok, detail=""):
    results.append((name, ok, detail))
    print(f"{'PASS' if ok else 'FAIL'}  {name}  {detail}")


class GatedHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def _gate(self):
        if "session=ok" not in (self.headers.get("Cookie") or ""):
            self.send_response(403)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return False
        return True

    def do_HEAD(self):
        if not self._gate():
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(PAYLOAD)))
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Content-Type", "application/octet-stream")
        self.end_headers()

    def do_GET(self):
        if not self._gate():
            return
        rng = self.headers.get("Range", "")
        if rng.startswith("bytes="):
            s, _, e = rng[6:].partition("-")
            start = int(s)
            end = int(e) if e else len(PAYLOAD) - 1
            body = PAYLOAD[start:end + 1]
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {start}-{end}/{len(PAYLOAD)}")
        else:
            body = PAYLOAD
            self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Accept-Ranges", "bytes")
        self.end_headers()
        self.wfile.write(body)


class NmHost:
    def __init__(self, env_extra):
        env = dict(os.environ, **env_extra)
        self.p = subprocess.Popen(
            [NMHOST], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, env=env, cwd=ROOT,
        )

    def send(self, obj, timeout=15):
        data = json.dumps(obj).encode()
        self.p.stdin.write(struct.pack("<I", len(data)) + data)
        self.p.stdin.flush()
        hdr = self._read_exact(4, timeout)
        n = struct.unpack("<I", hdr)[0]
        return json.loads(self._read_exact(n, timeout))

    def _read_exact(self, n, timeout):
        # Poll-based read with deadline (pipes have no select timeout portability issues on Linux: use select).
        import select
        buf = b""
        deadline = time.time() + timeout
        fd = self.p.stdout.fileno()
        while len(buf) < n:
            if time.time() > deadline:
                raise TimeoutError(f"nmhost silent after {timeout}s")
            r, _, _ = select.select([fd], [], [], 0.25)
            if r:
                chunk = os.read(fd, n - len(buf))
                if not chunk:
                    raise EOFError("nmhost closed stdout")
                buf += chunk
        return buf

    def stop(self):
        try:
            self.p.stdin.close()
            self.p.wait(timeout=5)
        except Exception:
            self.p.kill()


def start_api(data_dir, dl_dir):
    db = os.path.join(data_dir, "test.db")
    disc = os.path.join(data_dir, "discovery.json")
    log = open(os.path.join(data_dir, "api.log"), "ab")
    p = subprocess.Popen(
        [API_SERVER, "--db", db, "--discovery", disc, "--save-path", dl_dir],
        stdout=log, stderr=log, cwd=ROOT,
    )
    for _ in range(100):
        if os.path.exists(disc):
            return p, json.load(open(disc))
        time.sleep(0.1)
    raise RuntimeError("api_server did not publish discovery")


def stop_pid(pid):
    try:
        os.kill(pid, 15)
    except ProcessLookupError:
        pass
    for _ in range(50):
        try:
            os.kill(pid, 0)
            time.sleep(0.1)
        except ProcessLookupError:
            return


def main():
    if "--skip-build" not in sys.argv:
        env = dict(os.environ)
        env.setdefault("RUSTUP_HOME", "/home/user/.arena/rustup")
        env.setdefault("CARGO_HOME", "/home/user/.arena/cargo")
        env["PATH"] = env.get("PATH", "") + ":/home/user/.arena/cargo/bin"
        subprocess.run(
            ["cargo", "build", "-q", "-p", "dm-nmhost",
             "-p", "dm-api", "--example", "api_server"],
            cwd=ROOT, env=env, check=True,
        )

    tmp = tempfile.mkdtemp(prefix="getrix-e2e4-")
    data_dir = os.path.join(tmp, "data")
    dl_dir = os.path.join(tmp, "dl")
    os.makedirs(data_dir)
    os.makedirs(dl_dir)

    files = http.server.ThreadingHTTPServer(("127.0.0.1", 0), GatedHandler)
    file_port = files.server_address[1]
    threading.Thread(target=files.serve_forever, daemon=True).start()
    file_url = f"http://127.0.0.1:{file_port}/file.bin"

    api_proc, disc = start_api(data_dir, dl_dir)
    env_base = {"GETRIX_DATA_DIR": data_dir}
    nm = NmHost(env_base)
    try:
        # 1. hello
        r = nm.send({"v": 1, "id": "h1", "type": "hello", "payload": {}})
        check("hello_ack", r.get("type") == "hello_ack" and "takeover" in r["payload"]["features"], str(r.get("type")))

        # 2. cookie-gated add_download completes
        t0 = time.time()
        r = nm.send({"v": 1, "id": "a1", "type": "add_download", "payload": {
            "url": file_url, "save_path": dl_dir,
            "headers": {"Cookie": "session=ok"}}})
        dl_id = r["payload"]["id"]
        ack_ms = (time.time() - t0) * 1000
        state = None
        for _ in range(60):
            r = nm.send({"v": 1, "id": "l1", "type": "list", "payload": {"limit": 10}})
            row = next((x for x in r["payload"]["items"] if x["id"] == dl_id), None)
            if row and row["state"] in ("completed", "failed"):
                state = row["state"]
                break
            time.sleep(0.25)
        data = open(os.path.join(dl_dir, "file.bin"), "rb").read() if state == "completed" else b""
        check("cookie-gated download completes", state == "completed" and data == PAYLOAD,
              f"state={state} bytes={len(data)}")

        # 3. warm round-trip under 500ms
        os.remove(os.path.join(dl_dir, "file.bin"))
        t0 = time.time()
        r = nm.send({"v": 1, "id": "a2", "type": "add_download", "payload": {
            "url": file_url, "save_path": dl_dir,
            "headers": {"Cookie": "session=ok"}}})
        ack_ms2 = (time.time() - t0) * 1000
        check("takeover ack < 500ms (warm)", ack_ms2 < 500 and bool(r["payload"].get("id")),
              f"{ack_ms2:.0f}ms (cold was {ack_ms:.0f}ms)")

        # 6. unsupported version
        r = nm.send({"v": 99, "id": "v9", "type": "ping", "payload": {}})
        check("unsupported_version typed error",
              r.get("type") == "error" and r["payload"]["code"] == "unsupported_version",
              str(r["payload"].get("code")))
    finally:
        nm.stop()

    # 4. auto-start: kill app, nmhost relaunches via wrapper
    stop_pid(disc["pid"])
    try:
        os.remove(os.path.join(dl_dir, "file.bin"))
    except FileNotFoundError:
        pass
    wrapper = os.path.join(tmp, "fakeapp.sh")
    with open(wrapper, "w") as f:
        f.write(f"#!/bin/sh\nnohup {API_SERVER} --db {data_dir}/test.db "
                f"--discovery {data_dir}/discovery.json --save-path {dl_dir} "
                f">/dev/null 2>&1 &\n")
    os.chmod(wrapper, 0o755)
    nm = NmHost({**env_base, "GETRIX_APP_BIN": wrapper})
    try:
        t0 = time.time()
        r = nm.send({"v": 1, "id": "h2", "type": "hello", "payload": {}}, timeout=20)
        dt = time.time() - t0
        disc2 = json.load(open(os.path.join(data_dir, "discovery.json")))
        check("auto-start hello_ack", r.get("type") == "hello_ack", f"{dt:.2f}s pid={disc2.get('pid')}")
        auto_pid = disc2["pid"]
    finally:
        nm.stop()
    stop_pid(auto_pid)

    # 5. unreachable: no app, no binary
    try:
        os.remove(os.path.join(data_dir, "discovery.json"))
    except FileNotFoundError:
        pass
    nm = NmHost({**env_base, "GETRIX_APP_BIN": "/nonexistent/getrix"})
    try:
        r = nm.send({"v": 1, "id": "a3", "type": "add_download", "payload": {"url": file_url}}, timeout=20)
        p = r.get("payload", {})
        check("app_unreachable retryable",
              r.get("type") == "error" and p.get("code") == "app_unreachable" and p.get("retryable") is True,
              str(p.get("code")))
    finally:
        nm.stop()
        files.shutdown()

    failed = [r for r in results if not r[1]]
    print(f"\n{len(results) - len(failed)}/{len(results)} passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
