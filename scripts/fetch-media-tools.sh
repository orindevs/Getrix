#!/usr/bin/env bash
# Stage bundled media tools for packaging (docs/06 §2).
# Run BEFORE `cargo tauri build` on the build machine (Linux/macOS).
# Produces app/src-tauri/resources/media-tools/{manifest.json, …} which
# tauri.conf.json ships as package resources; the app seeds them into
# the managed components registry on first run.
#
# Integrity (audit 2026-12-24 #25): every archive must match the SHA-256
# pin in scripts/media-tools-pins.env BEFORE extraction/execution.
# Empty/mismatched pin = fail closed. Dev-only override:
# GETRIX_ALLOW_UNPINNED_MEDIA_TOOLS=1 (manifest then says pinned:false;
# never set it for a release build).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$ROOT/app/src-tauri/resources/media-tools"
PINS="$ROOT/scripts/media-tools-pins.env"
mkdir -p "$OUT"
# shellcheck disable=SC1090
set -a; . "$PINS"; set +a

os="$(uname -s | tr '[:upper:]' '[:lower:]')"
arch="$(uname -m)"
case "$os-$arch" in
  linux-x86_64)   deno_target="x86_64-unknown-linux-gnu"; deno_pin="${DENO_SHA256_X86_64_UNKNOWN_LINUX_GNU:-}"
                  ffmpeg_url="https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-amd64-static.tar.xz"
                  ffmpeg_pin="${FFMPEG_SHA256_LINUX_AMD64_TAR_XZ:-}" ;;
  linux-aarch64)  deno_target="aarch64-unknown-linux-gnu"; deno_pin="${DENO_SHA256_AARCH64_UNKNOWN_LINUX_GNU:-}"
                  ffmpeg_url="https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-arm64-static.tar.xz"
                  ffmpeg_pin="${FFMPEG_SHA256_LINUX_ARM64_TAR_XZ:-}" ;;
  darwin-x86_64)  deno_target="x86_64-apple-darwin"; deno_pin="${DENO_SHA256_X86_64_APPLE_DARWIN:-}"
                  ffmpeg_url="https://evermeet.cx/ffmpeg/getrelease/zip"
                  ffmpeg_pin="${FFMPEG_SHA256_MACOS_X64_ZIP:-}" ;;
  darwin-arm64)   deno_target="aarch64-apple-darwin"; deno_pin="${DENO_SHA256_AARCH64_APPLE_DARWIN:-}"
                  ffmpeg_url="https://evermeet.cx/ffmpeg/getrelease/ffmpeg_arm64/zip"
                  ffmpeg_pin="${FFMPEG_SHA256_MACOS_ARM64_ZIP:-}" ;;
  *) echo "fetch-media-tools: unsupported host $os-$arch" >&2; exit 1 ;;
esac

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

sha256_of() { sha256sum "$1" | cut -d' ' -f1; }
sha256_of_mac() { shasum -a 256 "$1" | cut -d' ' -f1; }
SHA_CMD=sha256_of
command -v sha256sum >/dev/null || SHA_CMD=sha256_of_mac

fetch() { curl -fsSL --proto '=https' --tlsv1.2 --max-time 600 -o "$1" "$2"; }

# verify_pin <label> <file> <expected-sha256-or-empty>
PINNED=true
verify_pin() {
  local label="$1" file="$2" expected="$3" actual
  actual="$($SHA_CMD "$file")"
  if [ -z "$expected" ]; then
    if [ "${GETRIX_ALLOW_UNPINNED_MEDIA_TOOLS:-}" = "1" ]; then
      echo "WARNING: $label has no pin in scripts/media-tools-pins.env (sha256=$actual) — dev override, NOT for release" >&2
      PINNED=false
      return 0
    fi
    echo "fetch-media-tools: $label pin is empty in scripts/media-tools-pins.env." >&2
    echo "Downloaded sha256=$actual — verify it via an independent channel, then record the pin (see pins file). Refusing to stage unpinned binaries." >&2
    rm -f "$file"
    exit 1
  fi
  if [ "$expected" != "$actual" ]; then
    echo "fetch-media-tools: $label checksum mismatch (pinned $expected, got $actual). Vendor archive changed or was tampered with; re-verify and update the pin deliberately." >&2
    rm -f "$file"
    exit 1
  fi
  echo "  $label sha256 pin OK"
}

echo "== yt-dlp ${YT_DLP_VERSION:-unset}"
[ -n "${YT_DLP_VERSION:-}" ] || { echo "fetch-media-tools: YT_DLP_VERSION empty in pins file" >&2; exit 1; }
fetch "$tmp/yt-dlp" \
  "https://github.com/yt-dlp/yt-dlp/releases/download/${YT_DLP_VERSION}/yt-dlp"
verify_pin "yt-dlp" "$tmp/yt-dlp" "${YT_DLP_SHA256_LINUX_MACOS:-}"
cp "$tmp/yt-dlp" "$OUT/yt-dlp"
chmod +x "$OUT/yt-dlp"

echo "== deno ${DENO_VERSION:-unset}"
[ -n "${DENO_VERSION:-}" ] || { echo "fetch-media-tools: DENO_VERSION empty in pins file (floating 'latest' is not allowed)" >&2; exit 1; }
fetch "$tmp/deno.zip" \
  "https://dl.deno.land/release/${DENO_VERSION}/deno-${deno_target}.zip"
verify_pin "deno" "$tmp/deno.zip" "$deno_pin"
cp "$tmp/deno.zip" "$OUT/deno.zip"

echo "== ffmpeg"
case "$ffmpeg_url" in
  *.tar.xz)
    fetch "$tmp/ffmpeg.tar.xz" "$ffmpeg_url"
    verify_pin "ffmpeg" "$tmp/ffmpeg.tar.xz" "$ffmpeg_pin"
    # Extract only the two binaries; reject absolute/traversal members.
    python3 - "$tmp/ffmpeg.tar.xz" "$tmp/ffbin" <<'PY'
import os, sys, tarfile
src, out = sys.argv[1], sys.argv[2]
os.makedirs(out, exist_ok=True)
with tarfile.open(src, "r:xz") as tf:
    for m in tf.getmembers():
        base = os.path.basename(m.name)
        if base not in ("ffmpeg", "ffprobe") or not m.isfile():
            continue
        if m.name.startswith("/") or ".." in m.name.split("/"):
            raise SystemExit(f"unsafe tar member: {m.name}")
        data = tf.extractfile(m).read()
        dest = os.path.join(out, base)
        with open(dest, "wb") as f:
            f.write(data)
        os.chmod(dest, 0o755)
PY
    ;;
  *)
    fetch "$tmp/ffmpeg.zip" "$ffmpeg_url"
    verify_pin "ffmpeg" "$tmp/ffmpeg.zip" "$ffmpeg_pin"
    python3 - "$tmp/ffmpeg.zip" "$tmp/ffbin" <<'PY'
import os, sys, zipfile
src, out = sys.argv[1], sys.argv[2]
os.makedirs(out, exist_ok=True)
with zipfile.ZipFile(src) as z:
    for n in z.namelist():
        base = os.path.basename(n.rstrip("/"))
        if base not in ("ffmpeg", "ffprobe") or n.endswith("/"):
            continue
        if n.startswith("/") or ".." in n.split("/"):
            raise SystemExit(f"unsafe zip member: {n}")
        dest = os.path.join(out, base)
        with open(dest, "wb") as f:
            f.write(z.read(n))
        os.chmod(dest, 0o755)
PY
    ;;
esac
ffmpeg_bin="$tmp/ffbin/ffmpeg"
[ -f "$ffmpeg_bin" ] || { echo "fetch-media-tools: ffmpeg binary not found in archive" >&2; exit 1; }
# Only now — after pin verification — is the binary executed.
ffmpeg_version="$("$ffmpeg_bin" -version 2>/dev/null | head -1 | sed -E 's/.*version ([^ ]+).*/\1/')"
[ -n "$ffmpeg_version" ] || ffmpeg_version="unknown"
python3 - "$tmp/ffbin" "$OUT/ffmpeg.zip" <<'PY'
import os, sys, zipfile
src, out = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
    for name in sorted(os.listdir(src)):
        z.write(os.path.join(src, name), name)
PY

echo "== manifest"
python3 - "$OUT" "$YT_DLP_VERSION" "$DENO_VERSION" "$ffmpeg_version" "$os" "$arch" \
  "$($SHA_CMD "$OUT/yt-dlp")" "$($SHA_CMD "$OUT/deno.zip")" "$($SHA_CMD "$OUT/ffmpeg.zip")" \
  "$PINNED" "$ffmpeg_url" "$ffmpeg_pin" <<'PY'
import json, sys, pathlib
out = pathlib.Path(sys.argv[1])
manifest = {
    "os": sys.argv[5],
    "arch": sys.argv[6],
    # sha256 values were checked against scripts/media-tools-pins.env
    # before staging (pinned=false only under the dev override).
    "pinned": sys.argv[10] == "true",
    "tools": [
        {"name": "yt-dlp", "version": sys.argv[2], "file": "yt-dlp", "kind": "raw", "sha256": sys.argv[7],
         "source": f"https://github.com/yt-dlp/yt-dlp/releases/download/{sys.argv[2]}/yt-dlp"},
        {"name": "deno", "version": sys.argv[3], "file": "deno.zip", "kind": "zip", "sha256": sys.argv[8],
         "source": f"https://dl.deno.land/release/{sys.argv[3]}/"},
        {"name": "ffmpeg", "version": sys.argv[4], "file": "ffmpeg.zip", "kind": "zip", "sha256": sys.argv[9],
         "source": sys.argv[11], "archiveSha256": sys.argv[12] or None},
    ],
}
(out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
print(json.dumps(manifest, indent=2))
PY
echo "fetch-media-tools: staged into $OUT (pinned=$PINNED)"
