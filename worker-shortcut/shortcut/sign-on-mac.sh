#!/bin/sh
# Sign the Getrix Shortcut on a Mac (macOS 12+, signed into iCloud).
# One command:  sh sign-on-mac.sh
# Produces Getrix.shortcut next to this script — tap/AirDrop it to an iPhone,
# tap "Add Shortcut", then share any TikTok/Instagram/X/Pinterest link to Getrix.
set -e
cd "$(dirname "$0")"
if [ ! -f Getrix-unsigned.shortcut ]; then
  echo "Getrix-unsigned.shortcut not found next to this script." >&2
  exit 1
fi
shortcuts sign --mode anyone --input Getrix-unsigned.shortcut --output Getrix.shortcut
echo "Signed: $(pwd)/Getrix.shortcut"
