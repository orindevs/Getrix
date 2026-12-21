//! Pure helpers for playing a torrent file before it finishes downloading.
//!
//! The piece scheduling itself lives in librqbit: an open
//! [`librqbit::FileStream`] registers its read position, and the live
//! torrent state requests the next ~32 MiB of pieces from that position
//! ahead of the normal queue (see `vendor/librqbit/src/torrent_state/
//! streaming.rs`). Seeking moves the registered position, so the
//! priority window follows the player. Getrix additionally enables its
//! sequential mode and raises the played file's priority, which keeps
//! the rest of the file arriving in order behind the playhead.
//!
//! This module only classifies files, maps MIME types, pairs subtitle
//! files with a video, and parses HTTP `Range` headers. It has no
//! engine or network dependency so it can be unit-tested directly and
//! reused by the Android shell later.

use crate::TorrentFile;

/// What a torrent file can be used for in a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Audio,
    Subtitle,
}

const VIDEO_EXTS: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "mov", "avi", "mpg", "mpeg", "ts", "m2ts", "wmv", "flv", "ogv",
    "3gp",
];
const AUDIO_EXTS: &[&str] = &[
    "mp3", "m4a", "aac", "flac", "ogg", "oga", "opus", "wav", "wma",
];
const SUBTITLE_EXTS: &[&str] = &["srt", "vtt", "ass", "ssa", "sub"];

/// Lowercase extension of the last path component, without the dot.
pub fn extension(path: &[String]) -> Option<String> {
    let name = path.last()?;
    let (_, ext) = name.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 8 {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

pub fn classify(path: &[String]) -> Option<MediaKind> {
    let ext = extension(path)?;
    if VIDEO_EXTS.contains(&ext.as_str()) {
        Some(MediaKind::Video)
    } else if AUDIO_EXTS.contains(&ext.as_str()) {
        Some(MediaKind::Audio)
    } else if SUBTITLE_EXTS.contains(&ext.as_str()) {
        Some(MediaKind::Subtitle)
    } else {
        None
    }
}

/// Whether the desktop WebView's built-in `<video>`/`<audio>` element
/// can be expected to decode this container. Chromium (WebView2 on
/// Windows, WebKitGTK on Linux, WKWebView on macOS) reliably handles
/// MP4/M4V/WebM video and common audio; Matroska/AVI/WMV and friends
/// are handed to an external player (VLC/mpv) instead of failing in
/// the built-in player. Codec support inside the container (e.g.
/// HEVC in MP4) still varies by OS, so the UI keeps the external
/// player one click away even for these.
pub fn builtin_player_supported(path: &[String]) -> bool {
    match extension(path).as_deref() {
        Some("mp4" | "m4v" | "webm" | "mov") => true,
        Some("mp3" | "m4a" | "aac" | "flac" | "ogg" | "oga" | "opus" | "wav") => true,
        _ => false,
    }
}

/// Content-Type for the stream endpoint. Unknown media falls back to
/// `application/octet-stream`; external players sniff the container.
pub fn mime_type(path: &[String]) -> &'static str {
    match extension(path).as_deref() {
        Some("mp4" | "m4v") => "video/mp4",
        Some("mkv") => "video/x-matroska",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("avi") => "video/x-msvideo",
        Some("mpg" | "mpeg") => "video/mpeg",
        Some("ts" | "m2ts") => "video/mp2t",
        Some("wmv") => "video/x-ms-wmv",
        Some("flv") => "video/x-flv",
        Some("ogv") => "video/ogg",
        Some("3gp") => "video/3gpp",
        Some("mp3") => "audio/mpeg",
        Some("m4a" | "aac") => "audio/mp4",
        Some("flac") => "audio/flac",
        Some("ogg" | "oga") => "audio/ogg",
        Some("opus") => "audio/opus",
        Some("wav") => "audio/wav",
        Some("wma") => "audio/x-ms-wma",
        Some("vtt") => "text/vtt; charset=utf-8",
        Some("srt") => "application/x-subrip; charset=utf-8",
        Some("ass" | "ssa") => "text/x-ssa; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn stem(path: &[String]) -> String {
    let name = path.last().map(String::as_str).unwrap_or("");
    match name.rsplit_once('.') {
        Some((stem, _)) => stem.to_ascii_lowercase(),
        None => name.to_ascii_lowercase(),
    }
}

/// Subtitle files that belong to `files[video_index]`: same directory
/// and either the same stem (`movie.srt`, `movie.en.srt`) or, when the
/// torrent has exactly one video file, any subtitle in that directory
/// (common for single-movie torrents with a `Subs/`-style layout only
/// when they sit beside the video; nested subtitle folders are matched
/// by stem regardless of directory).
pub fn subtitle_siblings(files: &[TorrentFile], video_index: usize) -> Vec<usize> {
    let Some(video) = files.get(video_index) else {
        return Vec::new();
    };
    let video_stem = stem(&video.path);
    let video_dir = &video.path[..video.path.len().saturating_sub(1)];
    let video_count = files
        .iter()
        .filter(|f| classify(&f.path) == Some(MediaKind::Video))
        .count();
    files
        .iter()
        .filter(|f| f.index != video_index && classify(&f.path) == Some(MediaKind::Subtitle))
        .filter(|f| {
            let sub_stem = stem(&f.path);
            let stem_match = sub_stem == video_stem
                || sub_stem
                    .strip_prefix(&video_stem)
                    .is_some_and(|rest| rest.starts_with(['.', '-', '_', ' ']));
            if stem_match {
                return true;
            }
            let sub_dir = &f.path[..f.path.len().saturating_sub(1)];
            video_count == 1 && sub_dir == video_dir
        })
        .map(|f| f.index)
        .collect()
}

/// A parsed single HTTP byte range, inclusive on both ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end_inclusive: u64,
}

impl ByteRange {
    pub fn len(&self) -> u64 {
        self.end_inclusive - self.start + 1
    }
    pub fn is_empty(&self) -> bool {
        false // ranges are validated non-empty at parse time
    }
}

/// Parse a `Range` header value against a file length.
///
/// Returns `Ok(None)` when there is no usable range (absent header or
/// a unit we do not understand — RFC 9110 says to ignore those and
/// serve the whole representation). Returns `Err(())` for a
/// syntactically valid `bytes` range that cannot be satisfied, which
/// the caller answers with `416` and `Content-Range: bytes */len`.
/// Multi-range requests are treated as unsatisfiable: media players
/// do not use them, and answering `416` is preferable to silently
/// sending the whole file to a player that asked for a slice.
pub fn parse_range(header: Option<&str>, len: u64) -> Result<Option<ByteRange>, ()> {
    let Some(header) = header else {
        return Ok(None);
    };
    let Some(spec) = header.trim().strip_prefix("bytes=") else {
        return Ok(None);
    };
    let spec = spec.trim();
    if spec.contains(',') || len == 0 {
        return Err(());
    }
    let (first, last) = spec.split_once('-').ok_or(())?;
    let (first, last) = (first.trim(), last.trim());
    if first.is_empty() {
        // Suffix range: last N bytes.
        let suffix: u64 = last.parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        let start = len.saturating_sub(suffix);
        return Ok(Some(ByteRange {
            start,
            end_inclusive: len - 1,
        }));
    }
    let start: u64 = first.parse().map_err(|_| ())?;
    if start >= len {
        return Err(());
    }
    let end_inclusive = if last.is_empty() {
        len - 1
    } else {
        let end: u64 = last.parse().map_err(|_| ())?;
        if end < start {
            return Err(());
        }
        end.min(len - 1)
    };
    Ok(Some(ByteRange {
        start,
        end_inclusive,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FilePriority;

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }
    fn file(index: usize, parts: &[&str]) -> TorrentFile {
        TorrentFile {
            index,
            path: path(parts),
            length: 1,
            downloaded: 0,
            priority: FilePriority::Normal,
        }
    }

    #[test]
    fn classifies_media_and_rejects_others() {
        assert_eq!(classify(&path(&["Movie.MKV"])), Some(MediaKind::Video));
        assert_eq!(classify(&path(&["a", "song.flac"])), Some(MediaKind::Audio));
        assert_eq!(
            classify(&path(&["movie.en.srt"])),
            Some(MediaKind::Subtitle)
        );
        assert_eq!(classify(&path(&["readme.txt"])), None);
        assert_eq!(classify(&path(&["noext"])), None);
        assert_eq!(classify(&path(&["archive.tar.gz"])), None);
    }

    #[test]
    fn builtin_support_is_container_based() {
        assert!(builtin_player_supported(&path(&["m.mp4"])));
        assert!(builtin_player_supported(&path(&["m.webm"])));
        assert!(!builtin_player_supported(&path(&["m.mkv"])));
        assert!(!builtin_player_supported(&path(&["m.avi"])));
    }

    #[test]
    fn subtitle_pairing_by_stem_and_single_video() {
        let files = vec![
            file(0, &["Movie", "movie.mkv"]),
            file(1, &["Movie", "movie.en.srt"]),
            file(2, &["Movie", "movie.srt"]),
            file(3, &["Movie", "Subs", "movie.fr.srt"]),
            file(4, &["Movie", "other.srt"]),
            file(5, &["Movie", "poster.jpg"]),
        ];
        // Single video: same-directory subtitles all pair, stem match
        // pairs across directories.
        assert_eq!(subtitle_siblings(&files, 0), vec![1, 2, 3, 4]);

        let two = vec![
            file(0, &["a.mkv"]),
            file(1, &["b.mkv"]),
            file(2, &["a.srt"]),
            file(3, &["c.srt"]),
        ];
        assert_eq!(subtitle_siblings(&two, 0), vec![2]);
        assert_eq!(subtitle_siblings(&two, 1), Vec::<usize>::new());
        assert_eq!(subtitle_siblings(&two, 99), Vec::<usize>::new());
    }

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range(None, 100), Ok(None));
        assert_eq!(parse_range(Some("items=0-9"), 100), Ok(None));
        assert_eq!(
            parse_range(Some("bytes=0-"), 100),
            Ok(Some(ByteRange {
                start: 0,
                end_inclusive: 99
            }))
        );
        assert_eq!(
            parse_range(Some("bytes=10-19"), 100),
            Ok(Some(ByteRange {
                start: 10,
                end_inclusive: 19
            }))
        );
        // End past EOF clamps.
        assert_eq!(
            parse_range(Some("bytes=90-9999"), 100),
            Ok(Some(ByteRange {
                start: 90,
                end_inclusive: 99
            }))
        );
        // Suffix range (players use it for MP4 moov-at-end probing).
        assert_eq!(
            parse_range(Some("bytes=-25"), 100),
            Ok(Some(ByteRange {
                start: 75,
                end_inclusive: 99
            }))
        );
        assert_eq!(
            parse_range(Some("bytes=-250"), 100),
            Ok(Some(ByteRange {
                start: 0,
                end_inclusive: 99
            }))
        );
        assert_eq!(parse_range(Some("bytes=100-"), 100), Err(()));
        assert_eq!(parse_range(Some("bytes=50-40"), 100), Err(()));
        assert_eq!(parse_range(Some("bytes=-0"), 100), Err(()));
        assert_eq!(parse_range(Some("bytes=0-9,20-29"), 100), Err(()));
        assert_eq!(parse_range(Some("bytes=abc-def"), 100), Err(()));
        assert_eq!(parse_range(Some("bytes=0-"), 0), Err(()));
    }
}
