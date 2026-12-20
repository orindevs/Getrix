#!/usr/bin/env python3
"""Spike B harness: framed ping -> dm-nmhost -> stub loopback server -> framed pong.

Throwaway spike script (docs/03 Phase 0). Run from repo root after
`cargo build -p dm-nmhost`:
    python3 docs/spikes/spike-b/harness.py
"""
import json, os, socket, struct, subprocess, sys, threading

BIN = os.path.join(os.getcwd(), "target/debug/dm-nmhost")
PORT = 47831

def frame(payload: bytes) -> bytes:
    return struct.pack("<I", len(payload)) + payload

def read_frame(stream) -> bytes:
    header = stream.read(4)
    assert len(header) == 4, "EOF before frame header"
    (n,) = struct.unpack("<I", header)
    data = b""
    while len(data) < n:
        chunk = stream.read(n - len(data))
        assert chunk, "EOF mid-frame"
        data += chunk
    return data

def stub_server(port, ready):
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port)); srv.listen(4); ready.set()
    srv.settimeout(10)
    try:
        while True:
            conn, _ = srv.accept()
            with conn:
                line = conn.makefile("r").readline()
                if not line: continue
                msg = json.loads(line)
                reply = {"v": 1, "id": msg.get("id",""), "type": "pong",
                         "payload": {"from": "stub", "echo_type": msg.get("type")}}
                conn.sendall((json.dumps(reply) + "\n").encode())
    except (socket.timeout, OSError):
        pass
    finally:
        srv.close()

def run_nmhost(messages, stub_port):
    env = dict(os.environ, GETRIX_STUB_ADDR=f"127.0.0.1:{stub_port}")
    proc = subprocess.Popen([BIN], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env)
    replies = []
    for m in messages:
        proc.stdin.write(frame(json.dumps(m).encode())); proc.stdin.flush()
        replies.append(json.loads(read_frame(proc.stdout)))
    proc.stdin.close(); proc.wait(timeout=5)
    return replies

def main():
    assert os.path.exists(BIN), f"{BIN} missing - run: cargo build -p dm-nmhost"
    ready = threading.Event()
    t = threading.Thread(target=stub_server, args=(PORT, ready), daemon=True); t.start(); ready.wait(5)
    r = run_nmhost([{"v":1,"id":"test-1","type":"ping","payload":{}}], PORT)
    print("ping reply:  ", r[0]); assert r[0]["type"] == "pong" and r[0]["id"] == "test-1"
    r = run_nmhost([{"v":99,"id":"test-2","type":"ping","payload":{}}], PORT)
    print("v99 reply:   ", r[0]); assert r[0]["payload"]["code"] == "unsupported_version"
    r = run_nmhost([{"v":1,"id":"test-3","type":"ping","payload":{}}], 47999)  # nothing listening
    print("down reply:  ", r[0]); assert r[0]["payload"]["code"] == "app_unreachable" and r[0]["payload"]["retryable"] is True
    print("SPIKE B HARNESS: PASS (3/3)")

if __name__ == "__main__":
    main()
