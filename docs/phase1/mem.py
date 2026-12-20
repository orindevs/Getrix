import subprocess, resource, time, os, hashlib, sys

W = "/home/user/getrix-mem"
os.makedirs(W, exist_ok=True)
port_file = os.path.join(W, "port.txt")
if os.path.exists(port_file): os.remove(port_file)
srv = subprocess.Popen(
    ["/home/user/getrix/target/debug/examples/serve", "--size-mb", "512",
     "--bps-kb", "0", "--mode", "normal", "--port-file", port_file],
    cwd="/home/user/getrix", stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
try:
    for _ in range(100):
        if os.path.exists(port_file) and os.path.getsize(port_file) > 0: break
        time.sleep(0.1)
    url = open(port_file).read().strip()
    dest = os.path.join(W, "out"); os.makedirs(dest, exist_ok=True)
    t0 = time.time()
    r = subprocess.run(["/home/user/getrix/target/debug/dm-cli", "get", url,
                        "--dest", dest, "--connections", "8"],
                       capture_output=True, text=True)
    el = time.time() - t0
    rss_kb = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    path = os.path.join(dest, "file.bin")
    size = os.path.getsize(path)
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""): h.update(chunk)
    print(f"url={url}")
    print(f"rc={r.returncode} stdout={r.stdout.strip()!r}")
    print(f"size={size} bytes elapsed={el:.2f}s throughput={size/el/1048576:.1f} MiB/s")
    print(f"child max RSS = {rss_kb/1024:.1f} MiB (limit: 50 MiB)")
    print(f"sha256={h.hexdigest()}")
    # verify pattern spot-check: byte i = (i*31+7)%251
    with open(path, "rb") as f:
        data = f.read(1 << 20)
    ok = all(data[i] == (i * 31 + 7) % 251 for i in range(0, len(data), 997))
    print(f"pattern spot-check: {'OK' if ok else 'MISMATCH'}")
finally:
    srv.terminate()
