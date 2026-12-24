#!/usr/bin/env python3
"""Regenerate docs/RELEASE_SBOM.txt from cargo metadata (audit supply lows).

Usage: python3 scripts/gen-sbom.py [--check]
  --check  fail if the committed SBOM differs from a fresh generation
           (ignoring the generated-date line), instead of writing it.
Requires cargo; uses --locked so the SBOM matches Cargo.lock exactly.
"""
import datetime
import json
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "docs" / "RELEASE_SBOM.txt"


def generate() -> str:
    try:
        proc = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--locked"],
            cwd=ROOT, capture_output=True, text=True, check=True)
    except FileNotFoundError:
        sys.exit("gen-sbom: cargo not found on PATH")
    except subprocess.CalledProcessError as e:
        sys.exit(f"gen-sbom: cargo metadata failed:\n{e.stderr}")
    meta = json.loads(proc.stdout)
    pkgs = sorted(
        {(p["name"], p["version"], p.get("license") or "UNKNOWN")
         for p in meta["packages"]})
    today = datetime.date.today().isoformat()
    lines = [
        "# Getrix release SBOM inventory (cargo metadata, crates.io + path deps)",
        f"# generated {today} by scripts/gen-sbom.py; {len(pkgs)} packages",
        "# name | version | license",
        *(f"{n} | {v} | {lic}" for n, v, lic in pkgs),
    ]
    return "\n".join(lines) + "\n"


def normalize(text: str) -> str:
    return "\n".join(l for l in text.splitlines()
                     if not l.startswith("# generated"))


if __name__ == "__main__":
    fresh = generate()
    if "--check" in sys.argv:
        current = OUT.read_text() if OUT.exists() else ""
        if normalize(current) != normalize(fresh):
            print("SBOM is stale: run python3 scripts/gen-sbom.py and commit "
                  "docs/RELEASE_SBOM.txt", file=sys.stderr)
            sys.exit(1)
        print("SBOM up to date")
    else:
        OUT.write_text(fresh)
        print(f"wrote {OUT.relative_to(ROOT)}")
