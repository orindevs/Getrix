//! Bundled Android ffmpeg discovery.
//!
//! Android cannot exec a downloaded binary from app data (W^X), so
//! the LGPL ffmpeg/ffprobe pair ships as executable `jniLibs`
//! (`libffmpeg.so` / `libffprobe.so`, extracted to
//! `nativeLibraryDir` — the same route as `libqjs.so`). yt-dlp's
//! `--ffmpeg-location <dir>/libffmpeg.so` handling derives the
//! ffprobe path by replacing `ffmpeg` in the filename, so the
//! companion must be named exactly `libffprobe.so` beside it.
//!
//! The binaries are built by `scripts/build-android-ffmpeg.sh`
//! (minimal component set, `--enable-gpl`/`--enable-nonfree` never
//! passed; see `docs/ANDROID_FFMPEG.md`). When they are absent
//! (x86_64 emulator, a build that skipped the script) discovery
//! returns `None` and the Delegate path keeps its honest
//! no-ffmpeg downgrade: combined single-file selector, no audio
//! conversion, subtitles as sidecar files, warnings in the job
//! snapshot and preset labels.

use std::path::{Path, PathBuf};

/// jniLibs name of the bundled ffmpeg executable (arm64-v8a).
pub const ANDROID_FFMPEG_LIB: &str = "libffmpeg.so";
/// jniLibs name of the bundled ffprobe executable (arm64-v8a).
/// yt-dlp derives this name from [`ANDROID_FFMPEG_LIB`].
pub const ANDROID_FFPROBE_LIB: &str = "libffprobe.so";

/// The bundled ffmpeg in `native_lib_dir`, when present as a real
/// file. This is the value for yt-dlp `--ffmpeg-location` /
/// [`crate::JobSpec::ffmpeg_location`]. ffprobe is not required for
/// merge/audio-convert/subtitle-embed; when the companion is
/// missing yt-dlp simply reports ffprobe unavailable and only
/// metadata/duration fixups degrade.
pub fn bundled_ffmpeg_in(native_lib_dir: &Path) -> Option<PathBuf> {
    let path = native_lib_dir.join(ANDROID_FFMPEG_LIB);
    path.is_file().then_some(path)
}

/// True when both bundled executables are present (the shipped
/// shape; used by tests/diagnostics, not as a gate).
pub fn bundled_ffmpeg_pair_in(native_lib_dir: &Path) -> bool {
    bundled_ffmpeg_in(native_lib_dir).is_some()
        && native_lib_dir.join(ANDROID_FFPROBE_LIB).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("getrix-ffmpeg-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bundled_ffmpeg_discovery_requires_real_file() {
        let dir = temp_dir("discovery");
        // Absent (x86_64 emulator / script not run): honest None.
        assert_eq!(bundled_ffmpeg_in(&dir), None);
        assert!(!bundled_ffmpeg_pair_in(&dir));
        // A directory with the right name is not an executable.
        std::fs::create_dir(dir.join(ANDROID_FFMPEG_LIB)).unwrap();
        assert_eq!(bundled_ffmpeg_in(&dir), None);
        std::fs::remove_dir(dir.join(ANDROID_FFMPEG_LIB)).unwrap();
        // Shipped shape: both executables side by side.
        std::fs::write(dir.join(ANDROID_FFMPEG_LIB), b"elf").unwrap();
        assert_eq!(bundled_ffmpeg_in(&dir), Some(dir.join("libffmpeg.so")));
        assert!(!bundled_ffmpeg_pair_in(&dir));
        std::fs::write(dir.join(ANDROID_FFPROBE_LIB), b"elf").unwrap();
        assert!(bundled_ffmpeg_pair_in(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
