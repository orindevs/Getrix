#!/usr/bin/env python3
"""Tail-idle benchmark (docs/10 §10 item 4).

Connections with different speeds: the server throttles by
connection index (first half fast, second half slow). Compares:
  - getrix dynamic splitting (dm-cli, 8 connections)
  - getrix static split (8 connections, engine min-split forced
    huge via env? no: static = one 8-way split, simulated by
    downloading 8 equal ranges sequentially with curl? )
  - aria2c -x8 -s8 with default 20M min split (near-static)

Tail-idle = time during the last 10% of the file when fewer than
the requested connections were busy. Measured from the server log
(per-connection first/last byte times), computed here.

Usage: python3 docs/phase1/tail-idle-bench.py [--size-mb 64]
"""
import argparse
import hashlib
import os
import socket
import subprocess
import sys
import threading
import time

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
WORK = "/home/user/getrix-tailbench"
CONNS = 8
FAST_BPS = 8 * 1024 * 1024   # 8 MiB/s
SLOW_BPS = 1 * 1024 * 1024   # 1 MiB/s
CHUNK = 256 * 1024

conn_log = []  # (idx, start_t, end_t, bytes)
conn_counter = [0]
lock = threading.Lock()
stop = threading.Event()


def pattern_byte(i):
    return (i * 31 + 7) % 251


def handle(conn, size):
    with lock:
        idx = conn_counter[0]
        conn_counter[0] += 1
    bps = FAST_BPS if idx % 2 == 0 else SLOW_BPS
    try:
        req = b""
        while b"\r\n\r\n" not in req:
            data = conn.recv(4096)
            if not data:
                return
            req += data
        text = req.decode("latin1")
        rng = None
        for line in text.split("\r\n"):
            if line.lower().startswith("range:"):
                rng = line.split(":", 1)[1].strip()
        start, end = 0, size - 1
        status = 200
        if rng and rng.startswith("bytes="):
            s, e = rng[6:].split("-", 1)
            start = int(s) if s else 0
            end = int(e) if e else size - 1
            status = 206
        length = end - start + 1
        t0 = time.monotonic()
        head = (
            f"HTTP/1.1 {status} X\r\nContent-Length: {length}\r\n"
            f"Accept-Ranges: bytes\r\n"
            f"Content-Range: bytes {start}-{end}/{size}\r\n"
            f"ETag: \"tailbench1\"\r\nConnection: keep-alive\r\n\r\n"
        )
        conn.sendall(head.encode())
        sent = 0
        offset = start
        while sent < length and not stop.is_set():
            n = min(CHUNK, length - sent)
            block = bytes(pattern_byte(offset + i) for i in range(n))
            conn.sendall(block)
            sent += n
            offset += n
            target = sent / bps
            elapsed = time.monotonic() - t0
            if target > elapsed:
                time.sleep(target - elapsed)
        with lock:
            conn_log.append((idx, t0, time.monotonic(), sent))
    except OSError:
        pass
    finally:
        try:
            conn.close()
        except OSError:
            pass


def handle_keepalive(conn, size):
    """One socket, many sequential range requests (HTTP/1.1)."""
    with lock:
        idx = conn_counter[0]
        conn_counter[0] += 1
    bps = FAST_BPS if idx % 2 == 0 else SLOW_BPS
    buf = b""
    try:
        while not stop.is_set():
            while b"\r\n\r\n" not in buf:
                data = conn.recv(4096)
                if not data:
                    raise OSError("closed")
                buf += data
            head, buf = buf.split(b"\r\n\r\n", 1)
            text = head.decode("latin1")
            rng = None
            for line in text.split("\r\n"):
                if line.lower().startswith("range:"):
                    rng = line.split(":", 1)[1].strip()
            start, end = 0, size - 1
            status = 200
            if rng and rng.startswith("bytes="):
                s, e = rng[6:].split("-", 1)
                start = int(s) if s else 0
                end = int(e) if e else size - 1
                status = 206
            length = end - start + 1
            t0 = time.monotonic()
            hdr = (
                f"HTTP/1.1 {status} X\r\nContent-Length: {length}\r\n"
                f"Accept-Ranges: bytes\r\n"
                f"Content-Range: bytes {start}-{end}/{size}\r\n"
                f"ETag: \"tailbench1\"\r\nConnection: keep-alive\r\n\r\n"
            )
            conn.sendall(hdr.encode())
            sent = 0
            offset = start
            while sent < length and not stop.is_set():
                n = min(CHUNK, length - sent)
                block = bytes(pattern_byte(offset + i) for i in range(n))
                conn.sendall(block)
                sent += n
                offset += n
                target = sent / bps
                elapsed = time.monotonic() - t0
                if target > elapsed:
                    time.sleep(target - elapsed)
            with lock:
                conn_log.append((idx, t0, time.monotonic(), sent))
    except OSError:
        pass
    finally:
        try:
            conn.close()
        except OSError:
            pass


def serve(size, port_file):
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    srv.listen(64)
    port = srv.getsockname()[1]
    with open(port_file, "w") as fh:
        fh.write(f"http://127.0.0.1:{port}/file.bin\n")
    srv.settimeout(0.5)
    while not stop.is_set():
        try:
            conn, _ = srv.accept()
        except socket.timeout:
            continue
        threading.Thread(target=handle_keepalive, args=(conn, size), daemon=True).start()
    srv.close()


def tail_idle(log, size, conns):
    """Tail-idle (docs/10 §10.4): during the last 10% of bytes,
    the time-weighted shortfall of busy connections below the
    requested count, normalized to seconds at full occupancy:
    idle = sum(max(0, conns - busy) * dt) / conns over the window.
    A static split with slow stragglers scores high; dynamic
    splitting keeps occupancy near-full and scores low."""
    if not log:
        return 0.0, 0.0
    # Merge each connection's request rows into busy segments.
    by_conn = {}
    for idx, s, e, n in log:
        by_conn.setdefault(idx, []).append((s, e, n))
    segs = []
    for idx, rows in by_conn.items():
        rows.sort()
        cs, ce, cn = rows[0]
        for s, e, n in rows[1:]:
            if s <= ce + 0.05:
                ce = max(ce, e)
                cn += n
            else:
                segs.append((idx, cs, ce, cn))
                cs, ce, cn = s, e, n
        segs.append((idx, cs, ce, cn))
    log = segs
    t_start = min(c[1] for c in log)
    t_end = max(c[2] for c in log)
    total = t_end - t_start
    # cumulative bytes over time (per-connection average rate)
    def cum_bytes(t):
        s = 0.0
        for _, a, b, n in log:
            if t <= a:
                continue
            frac = min(1.0, (t - a) / max(b - a, 1e-9))
            s += n * frac
        return s
    delivered = sum(c[3] for c in log)
    target = 0.9 * min(size, delivered)
    # t90 by bisection
    lo, hi = t_start, t_end
    for _ in range(40):
        mid = (lo + hi) / 2
        if cum_bytes(mid) < target:
            lo = mid
        else:
            hi = mid
    t90 = hi
    pts = sorted({t90, t_end} | {c[1] for c in log if t90 <= c[1] <= t_end} | {c[2] for c in log if t90 <= c[2] <= t_end})
    idle = 0.0
    for a, b in zip(pts, pts[1:]):
        busy = sum(1 for _, s, e, _ in log if s <= a < e)
        idle += max(0, conns - busy) * (b - a) / conns
    # Also report occupancy in the tail window: mean busy connections.
    window = max(t_end - t90, 1e-9)
    occ = sum((min(e, t_end) - max(s, t90)) for _, s, e, _ in log if e > t90 and s < t_end) / window
    return idle, occ


def run(label, cmd, dest, size):
    global conn_log, conn_counter
    with lock:
        conn_log = []
        conn_counter = [0]
    if os.path.isdir(dest):
        import shutil
        shutil.rmtree(dest)
    os.makedirs(dest, exist_ok=True)
    t0 = time.monotonic()
    proc = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if proc.returncode != 0:
        print(f"{label}: FAILED rc={proc.returncode} (see dest dir)")
        return 0.0, 0.0, "" 
    elapsed = time.monotonic() - t0
    with lock:
        log = list(conn_log)
    h = hashlib.sha256()
    target = os.path.join(dest, "file.bin")
    if os.path.exists(target):
        with open(target, "rb") as fh:
            for block in iter(lambda: fh.read(1024 * 1024), b""):
                h.update(block)
    idle, occ = tail_idle(log, size, CONNS)
    print(f"{label:28s} elapsed={elapsed:6.2f}s rc={proc.returncode} "
          f"conns={len(log)} tail_idle={idle:5.2f}s tail_occupancy={occ:.2f}/{CONNS} sha={h.hexdigest()[:16]}")
    return elapsed, idle, h.hexdigest()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--size-mb", type=int, default=64)
    args = ap.parse_args()
    size = args.size_mb * 1024 * 1024
    os.makedirs(WORK, exist_ok=True)
    port_file = os.path.join(WORK, "port.txt")
    if os.path.exists(port_file):
        os.remove(port_file)
    t = threading.Thread(target=serve, args=(size, port_file), daemon=True)
    t.start()
    for _ in range(100):
        if os.path.exists(port_file):
            break
        time.sleep(0.1)
    url = open(port_file).read().strip()
    cli = os.path.join(REPO, "target/debug/dm-cli")
    print(f"server: {url} ({args.size_mb} MiB, alternating {FAST_BPS//1024//1024} MiB/s fast / {SLOW_BPS//1024//1024} MiB/s slow per connection)")
    print(f"dm-cli present: {os.path.exists(cli)}")
    try:
        run("getrix dynamic x8", [cli, "get", url, "--dest", f"{WORK}/dyn", "--connections", "8"], f"{WORK}/dyn", size)
        # Static baseline: aria2c with default 20M min-split-size keeps
        # its initial 8-way split for most of the file.
        run("aria2c x8 s8 (20M split)", ["aria2c", "-x8", "-s8", "-d", f"{WORK}/static", "-o", "file.bin", "--file-allocation=none", url], f"{WORK}/static", size)
        run("aria2c x8 s8 k1M s1M", ["aria2c", "-x8", "-s8", "-k1M", "--min-split-size=1M", "-d", f"{WORK}/dyn2", "-o", "file.bin", "--file-allocation=none", url], f"{WORK}/dyn2", size)
    finally:
        stop.set()


if __name__ == "__main__":
    main()
