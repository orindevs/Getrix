#!/usr/bin/env python3
"""Phase 2 acceptance (shell level): kill-9 the API server mid-download,
restart it on the same database, and verify the interrupted download
auto-resumes and completes byte-identical.

Also spot-checks the security gates (401 without token, 403 with web
Origin) over real HTTP.

Prereqs (built once):
  cargo build -p dm-api --example api_server -p dm-testkit --example serve
"""
import hashlib
import http.client
import json
import os
import signal
import subprocess
import sys
import tempfile
import time

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
SERVE = os.path.join(REPO, "target/debug/examples/serve")
API = os.path.join(REPO, "target/debug/examples/api_server")
SIZE = 3 * 1024 * 1024


def wait_for(pred, timeout, what):
    deadline = time.time() + timeout
    while time.time() < deadline:
        v = pred()
        if v:
            return v
        time.sleep(0.15)
    raise AssertionError(f"timed out waiting for {what}")


def read_discovery(path):
    with open(path) as f:
        return json.load(f)


def api_call(port, token, path="/command", payload=None, method="POST",
             extra_headers=None):
    body = json.dumps(payload) if payload is not None else None
    headers = {"Authorization": f"Bearer {token}"}
    if extra_headers:
        headers.update(extra_headers)
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    conn.request(method, path, body=body, headers=headers)
    resp = conn.getresponse()
    data = resp.read().decode()
    conn.close()
    return resp.status, json.loads(data) if data else {}


def cmd(port, token, msg_type, payload):
    status, env = api_call(port, token, payload={
        "v": 1, "id": "restart-test", "type": msg_type, "payload": payload})
    assert status == 200, (status, env)
    assert env.get("type") != "error", env
    return env["payload"]


def start_api(work):
    disc = os.path.join(work, "discovery.json")
    proc = subprocess.Popen(
        [API, "--db", os.path.join(work, "getrix.db"),
         "--discovery", disc, "--save-path", os.path.join(work, "dl")],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    wait_for(lambda: os.path.exists(disc) and os.path.getsize(disc) > 0,
             15, "discovery file")
    return proc, read_discovery(disc)


def main():
    for p in (SERVE, API):
        if not os.path.exists(p):
            print(f"missing binary {p}; run the cargo build first", file=sys.stderr)
            return 2
    work = tempfile.mkdtemp(prefix="getrix-restart-")
    port_file = os.path.join(work, "serve-port.txt")
    serve = subprocess.Popen(
        [SERVE, "--size-mb", "3", "--bps-kb", "512", "--mode", "normal",
         "--port-file", port_file],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    api = None
    try:
        wait_for(lambda: os.path.exists(port_file) and os.path.getsize(port_file) > 0,
                 15, "test server port file")
        url = open(port_file).read().strip()
        print(f"[setup] test server: {url}")

        api, disc = start_api(work)
        port, token = disc["port"], disc["token"]
        print(f"[setup] api server: 127.0.0.1:{port}")

        # Security spot-checks over real HTTP.
        status, _ = api_call(port, "wrong-token", path="/health", payload=None, method="GET")
        assert status == 401, status
        status, env = api_call(port, token, path="/health", payload=None, method="GET",
                               extra_headers={"Origin": "https://evil.example"})
        assert status == 403 and env["payload"]["code"] == "web_origin_rejected", (status, env)
        print("[security] 401 without token, 403 with web Origin: OK")

        row = cmd(port, token, "add_download", {"url": url, "connections": 1})
        dl_id = row["id"]
        print(f"[add] download {dl_id}")

        def downloading_with_progress():
            r = cmd(port, token, "get_details", {"id": dl_id})
            d = r["download"]
            return d if d["state"] == "downloading" and d["downloaded"] > 0 else None

        d = wait_for(downloading_with_progress, 30, "downloading with progress")
        print(f"[kill] state=downloading downloaded={d['downloaded']} -> SIGKILL api server")
        api.send_signal(signal.SIGKILL)
        api.wait()
        api = None

        # Restart on the same DB; token rotates, discovery file is rewritten.
        # (start_api may read the stale file first — poll until it changes.)
        api, _stale = start_api(work)
        disc_path = os.path.join(work, "discovery.json")

        def rotated():
            try:
                d = read_discovery(disc_path)
            except Exception:
                return None
            return d if d["token"] != token else None

        disc2 = wait_for(rotated, 15, "rotated token")
        port, token = disc2["port"], disc2["token"]
        print(f"[restart] api server back on 127.0.0.1:{port} (new token)")

        def completed():
            r = cmd(port, token, "get_details", {"id": dl_id})
            return r if r["download"]["state"] == "completed" else None

        done = wait_for(completed, 90, "auto-resumed download to complete")
        print(f"[done] state=completed size={done['download']['size']}")

        path = os.path.join(work, "dl", "file.bin")
        data = open(path, "rb").read()
        expected = bytes((i * 31 + 7) % 251 for i in range(SIZE))
        assert data == expected, "downloaded bytes differ from pattern payload"
        print(f"[verify] sha256={hashlib.sha256(data).hexdigest()} matches pattern payload")
        print("RESTART TEST: PASS")
        return 0
    finally:
        if api is not None:
            api.terminate()
        serve.terminate()


if __name__ == "__main__":
    sys.exit(main())
