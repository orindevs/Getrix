#!/bin/sh
# Deterministic fake yt-dlp for Spike D (docs/06 section 12 test strategy).
for a in "$@"; do
  if [ "$a" = "-J" ]; then
    printf '%s\n' '{"id":"fake123","title":"Fake Fixture Video","uploader":"Spike D","duration":42.5,"formats":[{"format_id":"18"},{"format_id":"22"}]}'
    exit 0
  fi
done
printf '%s\n' '[download] Destination: fake.mp4'
printf '%s\n' '{"downloaded_bytes":1000,"total_bytes":8000,"speed":250.0,"eta_seconds":28.0,"fragment_index":null,"fragment_count":null}'
printf '%s\n' '{"downloaded_bytes":4000,"total_bytes":8000,"speed":500.0,"eta_seconds":8.0,"fragment_index":null,"fragment_count":null}'
printf '%s\n' '{"downloaded_bytes":8000,"total_bytes":8000,"speed":null,"eta_seconds":0.0,"fragment_index":null,"fragment_count":null}'
printf '%s\n' '[download] 100% of 8.00KiB in 00:01'
# honor -o <path>: create the output file
prev=""
for a in "$@"; do [ "$prev" = "-o" ] && : > "$a"; prev="$a"; done
exit 0
