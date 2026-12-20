#!/bin/sh
# Diagnostic only: no installation, network access or build. Linux Tauri may
# require additional libraries depending on distribution and desktop features.
set -eu
if ! command -v pkg-config >/dev/null 2>&1; then
  echo 'pkg-config is required' >&2
  exit 1
fi
missing=0
for module in gdk-3.0 webkit2gtk-4.1 ayatana-appindicator3-0.1 librsvg-2.0; do
  if pkg-config --exists "$module"; then
    printf 'found %s\n' "$module"
  else
    printf 'missing %s\n' "$module" >&2
    missing=1
  fi
done
exit "$missing"
