#!/usr/bin/env bash
# Stage bundled media tools for packaging (docs/06 §2).
# Run BEFORE `cargo tauri build` on the build machine (Linux/macOS).
# Produces app/src-tauri/resources/media-tools/{manifest.json, …} which
# tauri.conf.json ships as package resources; the app seeds them into
# the managed components registry on first run.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$ROOT/app/src-tauri/resources/media-tools"
mkdir -p "$OUT"

# Pinned to the extractor-list pin used by scripts/check-allowlist.
YT_DLP_VERSION="2026.12.06"

os="$(uname -s | tr '[:upper:]' '[:lower:]')"
arch="$(uname -m)"
case "$os-$arch" in
  linux-x86_64)   deno_target="x86_64-unknown-linux-gnu"; ffmpeg_url="https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-amd64-static.tar.xz" ;;
  linux-aarch64)  deno_target="aarch64-unknown-linux-gnu"; ffmpeg_url="https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-arm64-static.tar.xz" ;;
  darwin-x86_64)  deno_target="x86_64-apple-darwin"; ffmpeg_url="https://evermeet.cx/ffmpeg/getrelease/zip" ;;
  darwin-arm64)   deno_target="aarch64-apple-darwin"; ffmpeg_url="https://evermeet.cx/ffmpeg/getrelease/ffmpeg_arm64/zip" ;;
  *) echo "fetch-media-tools: unsupported host $os-$arch" >&2; exit 1 ;;
esac

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

sha256_of() { sha256sum "$1" | cut -d' ' -f1; }
sha256_of_mac() { shasum -a 256 "$1" | cut -d' ' -f1; }
SHA_CMD=sha256_of
command -v sha256sum >/dev/null || SHA_CMD=sha256_of_mac

echo "== yt-dlp ${YT_DLP_VERSION}"
if [ "$os" = "darwin" ]; then yt_asset="yt-dlp"; else yt_asset="yt-dlp"; fi
curl -fsSL -o "$OUT/yt-dlp" \
  "https://github.com/yt-dlp/yt-dlp/releases/download/${YT_DLP_VERSION}/${yt_asset}"
curl -fsSL -o "$tmp/SHA2-256SUMS" \
  "https://github.com/yt-dlp/yt-dlp/releases/download/${YT_DLP_VERSION}/SHA2-256SUMS"
expected="$(grep -E "(\*|\s)${yt_asset}\$" "$tmp/SHA2-256SUMS" | awk '{print $1}' | head -1)"
actual="$($SHA_CMD "$OUT/yt-dlp")"
if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
  echo "fetch-media-tools: yt-dlp checksum mismatch (expected ${expected:-none}, got $actual)" >&2
  exit 1
fi
chmod +x "$OUT/yt-dlp"

echo "== deno"
# dl.deno.land moved latest.txt → release-latest.txt (old path 404s).
deno_version="$(curl -fsSL https://dl.deno.land/release-latest.txt | tr -d '[:space:]')"
[ -n "$deno_version" ] || { echo "fetch-media-tools: empty deno version" >&2; exit 1; }
curl -fsSL -o "$OUT/deno.zip" \
  "https://dl.deno.land/release/${deno_version}/deno-${deno_target}.zip"
curl -fsSL -o "$tmp/deno.sha256" \
  "https://dl.deno.land/release/${deno_version}/deno-${deno_target}.zip.sha256sum"
expected="$(awk '{print $1}' "$tmp/deno.sha256" | head -1)"
actual="$($SHA_CMD "$OUT/deno.zip")"
if [ "$expected" != "$actual" ]; then
  echo "fetch-media-tools: deno checksum mismatch (expected $expected, got $actual)" >&2
  exit 1
fi

echo "== ffmpeg"
case "$ffmpeg_url" in
  *.tar.xz)
    curl -fsSL -o "$tmp/ffmpeg.tar.xz" "$ffmpeg_url"
    tar -xJf "$tmp/ffmpeg.tar.xz" -C "$tmp"
    ;;
  *)
    curl -fsSL -o "$tmp/ffmpeg.zip" "$ffmpeg_url"
    python3 - "$tmp/ffmpeg.zip" "$tmp" <<'PY'
import sys, zipfile, os
zf, out = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(zf) as z:
    for n in z.namelist():
        if n.rstrip("/").endswith(("ffmpeg", "ffprobe")) and not n.endswith("/"):
            z.extract(n, out)
            os.chmod(os.path.join(out, n), 0o755)
PY
    ;;
esac
ffmpeg_bin="$(find "$tmp" -type f -name ffmpeg | head -1)"
[ -n "$ffmpeg_bin" ] || { echo "fetch-media-tools: ffmpeg binary not found in archive" >&2; exit 1; }
chmod +x "$ffmpeg_bin"
ffmpeg_version="$("$ffmpeg_bin" -version 2>/dev/null | head -1 | sed -E 's/.*version ([^ ]+).*/\1/')"
[ -n "$ffmpeg_version" ] || ffmpeg_version="unknown"
# Repack as a flat zip: install_bytes expects <binary_name> at the root
# or under one directory level (extract_zip_binary suffix rule).
rm -rf "$tmp/ffpack" && mkdir -p "$tmp/ffpack"
cp "$ffmpeg_bin" "$tmp/ffpack/ffmpeg"
ffprobe_bin="$(find "$tmp" -type f -name ffprobe | head -1 || true)"
[ -n "$ffprobe_bin" ] && cp "$ffprobe_bin" "$tmp/ffpack/ffprobe"
python3 - "$tmp/ffpack" "$OUT/ffmpeg.zip" <<'PY'
import os, sys, zipfile
src, out = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
    for name in sorted(os.listdir(src)):
        z.write(os.path.join(src, name), name)
PY

echo "== manifest"
deno_file_version="$deno_version"
python3 - "$OUT" "$YT_DLP_VERSION" "$deno_file_version" "$ffmpeg_version" "$os" "$arch" "$($SHA_CMD "$OUT/yt-dlp")" "$($SHA_CMD "$OUT/deno.zip")" "$($SHA_CMD "$OUT/ffmpeg.zip")" <<'PY'
import json, sys, pathlib
out = pathlib.Path(sys.argv[1])
manifest = {
    "os": sys.argv[5],
    "arch": sys.argv[6],
    "tools": [
        {"name": "yt-dlp", "version": sys.argv[2], "file": "yt-dlp", "kind": "raw", "sha256": sys.argv[7]},
        {"name": "deno", "version": sys.argv[3], "file": "deno.zip", "kind": "zip", "sha256": sys.argv[8]},
        {"name": "ffmpeg", "version": sys.argv[4], "file": "ffmpeg.zip", "kind": "zip", "sha256": sys.argv[9]},
    ],
}
(out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
print(json.dumps(manifest, indent=2))
PY

echo "fetch-media-tools: staged into $OUT"
