"""Run the bundled yt-dlp zipapp in-process (Chaquopy CPython).

The zipapp is a zip with a top-level yt_dlp package; adding its path to
sys.path makes it importable. This is the exact mechanism the full
flavor will use, with the zipapp replaced (signed, rollback) on update
in full, and pinned in the AAB in play.
"""
import contextlib
import importlib
import io
import os
import runpy
import sys

# (path, mtime_ns, size) of the zipapp whose yt_dlp package is
# currently imported. The Full flavor swaps the zipapp in place on
# self-update/rollback; without purging sys.modules the interpreter
# would keep running the old code until the process restarts.
_loaded_zip = None


def _activate(zipapp_path: str) -> None:
    global _loaded_zip
    try:
        st = os.stat(zipapp_path)
        stamp = (zipapp_path, st.st_mtime_ns, st.st_size)
    except OSError:
        stamp = (zipapp_path, None, None)
    if stamp != _loaded_zip:
        for name in [n for n in sys.modules
                     if n == "yt_dlp" or n.startswith("yt_dlp.")
                     or n == "yt_dlp_ejs" or n.startswith("yt_dlp_ejs.")]:
            del sys.modules[name]
        # Drop every other zipapp location so imports cannot resolve
        # to a stale copy (bundled/staging/previous paths).
        sys.path[:] = [p for p in sys.path
                       if not (p.endswith(".zip") and "yt-dlp" in p)]
        importlib.invalidate_caches()
        _loaded_zip = stamp
    if zipapp_path not in sys.path:
        sys.path.insert(0, zipapp_path)


def yt_dlp_version(zipapp_path: str) -> str:
    _activate(zipapp_path)
    out = io.StringIO()
    old_argv = sys.argv
    sys.argv = ["yt-dlp", "--version"]
    try:
        with contextlib.redirect_stdout(out):
            try:
                runpy.run_path(zipapp_path, run_name="__main__")
            except SystemExit as e:
                if e.code not in (0, None):
                    raise RuntimeError(f"yt-dlp exited {e.code}: {out.getvalue()}")
    finally:
        sys.argv = old_argv
    return out.getvalue().strip()


def python_version() -> str:
    return sys.version


class _Tee(io.TextIOBase):
    """Combined-output sink: in-memory buffer + streaming log file.

    Rust tails the log file for live download progress while the run
    is in flight; the buffer becomes the returned output string.
    """

    def __init__(self, log_path: str):
        self.buf = io.StringIO()
        self.log = open(log_path, "a", encoding="utf-8", errors="replace") if log_path else None

    def write(self, text):
        self.buf.write(text)
        if self.log is not None:
            self.log.write(text)
            self.log.flush()
        return len(text)

    def flush(self):
        self.buf.flush()
        if self.log is not None:
            self.log.flush()

    def close(self):
        if self.log is not None:
            self.log.close()
            self.log = None


def yt_dlp_run(zipapp_path: str, args, log_path: str = "") -> list:
    """Run yt-dlp with an argv list; return [exit_code, combined_output]."""
    _activate(zipapp_path)
    out = _Tee(log_path or "")
    old_argv = sys.argv
    sys.argv = ["yt-dlp"] + [str(a) for a in args]
    code = 0
    try:
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            try:
                runpy.run_path(zipapp_path, run_name="__main__")
            except SystemExit as e:
                code = e.code if isinstance(e.code, int) else (0 if e.code is None else 1)
    finally:
        sys.argv = old_argv
        out.flush()
        result = out.buf.getvalue()
        out.close()
    return [code, result]
