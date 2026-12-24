#!/usr/bin/env python3
"""Installer extension zips must match the current extension build.

Audit supply lows: app/src-tauri/resources/extensions/*.zip were stale
(manifest v0.1.0 while the extension was v1.0.1), so installers shipped
an old extension. Zip bytes are not deterministic (timestamps), so this
compares member names + uncompressed contents, and the manifest version
against extensions/package.json.

Run after `cd extensions && node build.mjs pack`:
  python3 scripts/check-extension-zips.py
To refresh the installer copies:
  cp extensions/dist-zips/getrix-{chrome,firefox}.zip \
     app/src-tauri/resources/extensions/
"""
import json
import pathlib
import sys
import zipfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
PAIRS = [
    ("extensions/dist-zips/getrix-chrome.zip",
     "app/src-tauri/resources/extensions/getrix-chrome.zip"),
    ("extensions/dist-zips/getrix-firefox.zip",
     "app/src-tauri/resources/extensions/getrix-firefox.zip"),
]


def members(path: pathlib.Path) -> dict:
    with zipfile.ZipFile(path) as z:
        return {n: z.read(n) for n in z.namelist() if not n.endswith("/")}


def main() -> int:
    want_version = json.loads(
        (ROOT / "extensions/package.json").read_text())["version"]
    fail = 0
    for built_rel, shipped_rel in PAIRS:
        built, shipped = ROOT / built_rel, ROOT / shipped_rel
        if not built.exists():
            print(f"missing {built_rel} — run: cd extensions && node build.mjs pack",
                  file=sys.stderr)
            fail = 1
            continue
        if not shipped.exists():
            print(f"missing {shipped_rel}", file=sys.stderr)
            fail = 1
            continue
        a, b = members(built), members(shipped)
        if a != b:
            diff = sorted(set(a) ^ set(b)) or \
                [n for n in a if a[n] != b.get(n)]
            print(f"STALE {shipped_rel}: differs from {built_rel} in "
                  f"{diff[:5]}{'...' if len(diff) > 5 else ''} — refresh it "
                  f"(see script header)", file=sys.stderr)
            fail = 1
        manifest = json.loads(b["manifest.json"])
        if manifest.get("version") != want_version:
            print(f"STALE {shipped_rel}: manifest version "
                  f"{manifest.get('version')} != package.json {want_version}",
                  file=sys.stderr)
            fail = 1
    if not fail:
        print("extension zips: installer copies match current build")
    return fail


if __name__ == "__main__":
    sys.exit(main())
