#!/usr/bin/env python3
"""Local verification for media format selection + ffmpeg merge.

Synthetic Instagram-shaped formats (DASH video-only + audio-only,
progressive combined with acodec=None, portrait dimensions) are fed
to the bundled yt-dlp. Asserts:

1. Preset selectors (Best / 1080p / 720p, mirroring
   crates/dm-media/src/model.rs) always resolve to a selection
   carrying audio — never a lone silent video-only stream
   (DASH legs carry acodec="none" and must merge with ba).
2. Portrait caps pick the right rendition (1080x1920 is "1080p").
3. A real delegate-shaped download (explicit video+audio selector,
   --merge-output-format mp4, progress template) merges with
   ffmpeg and ffprobe shows both a video and an audio stream in
   the output MP4.

No network beyond a loopback HTTP server; no Instagram credentials.
Run: python3 scripts/test-media-merge.py
"""
import functools
import http.server
import json
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
YT_DLP = ROOT / "app/src-tauri/gen/android/app/src/main/assets/yt-dlp"
sys.path.insert(0, str(YT_DLP))
from yt_dlp import YoutubeDL  # noqa: E402

# Mirrors crates/dm-media/src/model.rs preset_selector().
PRESETS = {
    "best": "bv+ba/b",
    "1080p": "bv[width<=1080][height>1080]+ba/b[width<=1080][height>1080]"
             "/bv[height<=1080]+ba/b[height<=1080]/bv+ba/b",
    "720p": "bv[width<=720][height>720]+ba/b[width<=720][height>720]"
            "/bv[height<=720]+ba/b[height<=720]/bv+ba/b",
    "audio": "ba/b",
}


def ig_formats(base="http://127.0.0.1"):
    """Instagram-like: DASH split + progressive combined (acodec None)."""
    return [
        dict(format_id="dash-v1080", ext="mp4", width=1080, height=1920,
             vcodec="avc1.640028", acodec="none", tbr=4000,
             protocol="https", url=f"{base}/v1080.mp4"),
        dict(format_id="dash-v720", ext="mp4", width=720, height=1280,
             vcodec="avc1", acodec="none", tbr=2000,
             protocol="https", url=f"{base}/v720.mp4"),
        dict(format_id="dash-a", ext="m4a", vcodec="none",
             acodec="mp4a.40.2", abr=128, tbr=128,
             protocol="https", url=f"{base}/a.m4a"),
        dict(format_id="prog720", ext="mp4", width=720, height=1280,
             vcodec="avc1", acodec=None, tbr=1800,
             protocol="https", url=f"{base}/prog720.mp4"),
        dict(format_id="prog360", ext="mp4", width=360, height=640,
             vcodec="avc1", acodec=None, tbr=700,
             protocol="https", url=f"{base}/prog360.mp4"),
    ]


def select(selector, formats):
    ydl = YoutubeDL({"format": selector, "quiet": True, "no_warnings": True})
    out = ydl.process_ie_result(
        {"id": "x", "title": "x", "formats": [dict(f) for f in formats]},
        download=False)
    return out.get("requested_formats") or [out]


def has_audio(fmt):
    # yt-dlp semantics: "none" = absent, missing/None = unknown
    # (combined progressive), a codec name = present.
    return fmt.get("acodec") != "none"


def check_selectors():
    fmts = ig_formats()
    expect = {
        "best": ["dash-v1080", "dash-a"],
        "1080p": ["dash-v1080", "dash-a"],
        "720p": ["dash-v720", "dash-a"],
        "audio": ["dash-a"],
    }
    for name, sel in PRESETS.items():
        got = [f["format_id"] for f in select(sel, fmts)]
        assert got == expect[name], f"{name} ({sel}) -> {got}, want {expect[name]}"
        assert any(has_audio(f) for f in select(sel, fmts)), f"{name} silent"
        print(f"ok selector {name}: {got}")

    # Boundary: a video format whose acodec is unknown is, to
    # yt-dlp, a combined file (Instagram progressive formats look
    # exactly like this) — no selector can distinguish it from a
    # misreported silent stream, and real DASH representations
    # carry acodec="none" (asserted above). Document, don't assert
    # a merge here.
    fmts_unknown = ig_formats()
    for f in fmts_unknown:
        if f["format_id"].startswith("dash-v"):
            f.pop("acodec")
    got = [f["format_id"] for f in select(PRESETS["best"], fmts_unknown)]
    print(f"note selector best unknown-acodec (extractor metadata "
          f"boundary): {got}")

    # No audio-only stream anywhere: combined fallback, still audio.
    fmts_combined = [f for f in ig_formats() if f["format_id"] != "dash-a"]
    got = select(PRESETS["best"], fmts_combined)
    assert len(got) == 1 and has_audio(got[0]), \
        f"combined-only best -> {[f['format_id'] for f in got]}"
    print(f"ok selector best combined-only: {[f['format_id'] for f in got]}")


def make_media(d: Path):
    def run(*args):
        subprocess.run(["ffmpeg", "-y", "-v", "error", *args], check=True)
    # Video-only portrait files + audio-only + combined.
    for name, size in [("v1080.mp4", "1080x1920"), ("v720.mp4", "720x1280")]:
        run("-f", "lavfi", "-i", f"testsrc2=size={size}:rate=15:duration=2",
            "-an", "-c:v", "libx264", "-preset", "ultrafast", str(d / name))
    run("-f", "lavfi", "-i", "sine=frequency=440:duration=2",
        "-vn", "-c:a", "aac", str(d / "a.m4a"))
    run("-f", "lavfi", "-i", "testsrc2=size=720x1280:rate=15:duration=2",
        "-f", "lavfi", "-i", "sine=frequency=440:duration=2",
        "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac",
        "-shortest", str(d / "prog720.mp4"))
    run("-f", "lavfi", "-i", "testsrc2=size=360x640:rate=15:duration=2",
        "-f", "lavfi", "-i", "sine=frequency=440:duration=2",
        "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac",
        "-shortest", str(d / "prog360.mp4"))


def check_merge():
    with tempfile.TemporaryDirectory() as td:
        d = Path(td)
        make_media(d)
        handler = functools.partial(
            http.server.SimpleHTTPRequestHandler, directory=str(d))
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        base = f"http://127.0.0.1:{server.server_address[1]}"
        try:
            progress = []
            ydl = YoutubeDL({
                # Delegate-shaped: explicit quality-option selector,
                # mp4 merge container, progress template lines.
                "format": "dash-v1080+dash-a",
                "merge_output_format": "mp4",
                "outtmpl": str(d / "out.%(ext)s"),
                "quiet": True, "no_warnings": True,
                "progress_hooks": [lambda p: progress.append(p["status"])],
            })
            info = {"id": "x", "title": "x", "formats": ig_formats(base)}
            ydl.process_ie_result(info, download=True)
        finally:
            server.shutdown()
        out = d / "out.mp4"
        assert out.exists(), f"merged output missing: {list(d.iterdir())}"
        probe = json.loads(subprocess.run(
            ["ffprobe", "-v", "error", "-show_streams", "-show_format",
             "-of", "json", str(out)],
            check=True, capture_output=True, text=True).stdout)
        kinds = [s["codec_type"] for s in probe["streams"]]
        assert "video" in kinds and "audio" in kinds, \
            f"merged MP4 streams {kinds} — audio missing!"
        assert "mp4" in probe["format"]["format_name"] or \
            "mov" in probe["format"]["format_name"], probe["format"]
        assert "downloading" in progress and "finished" in progress, progress
        print(f"ok merge: out.mp4 streams={kinds} "
              f"format={probe['format']['format_name']} progress={progress}")


if __name__ == "__main__":
    check_selectors()
    check_merge()
    print("ALL PASS")
