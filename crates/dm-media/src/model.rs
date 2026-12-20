//! Typed models for `yt-dlp -J` probe output (docs/06 section 4).
//! Unknown fields are kept via `#[serde(flatten)]` into a JSON map so
//! extractor additions never break parsing.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// One entry in `formats[]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Format {
    /// Format identifier (string or number depending on extractor).
    #[serde(default, deserialize_with = "string_or_number")]
    pub format_id: Option<String>,
    /// Container/extension (`mp4`, `webm`, `m4a`, …).
    #[serde(default)]
    pub ext: Option<String>,
    /// Pixel width, when known.
    #[serde(default)]
    pub width: Option<u64>,
    /// Pixel height, when known.
    #[serde(default)]
    pub height: Option<u64>,
    /// Frames per second, when known.
    #[serde(default)]
    pub fps: Option<f64>,
    /// `resolution` string as reported (`1280x720`), when present.
    #[serde(default)]
    pub resolution: Option<String>,
    /// Video codec (`avc1…`, `vp9`, `none` for audio-only).
    #[serde(default)]
    pub vcodec: Option<String>,
    /// Audio codec (`mp4a…`, `opus`, `none` for video-only).
    #[serde(default)]
    pub acodec: Option<String>,
    /// Total bitrate (Kbit/s), when reported.
    #[serde(default)]
    pub tbr: Option<f64>,
    /// Audio bitrate (Kbit/s), when reported.
    #[serde(default)]
    pub abr: Option<f64>,
    /// Video bitrate (Kbit/s), when reported.
    #[serde(default)]
    pub vbr: Option<f64>,
    /// Exact file size in bytes, when reported.
    #[serde(default)]
    pub filesize: Option<u64>,
    /// Estimated file size in bytes, when reported.
    #[serde(default)]
    pub filesize_approx: Option<u64>,
    /// Delivery protocol (`https`, `m3u8_native`, `http_dash_segments`, …).
    #[serde(default)]
    pub protocol: Option<String>,
    /// Human-readable format note (`720p`, `storyboard`, …).
    #[serde(default)]
    pub format_note: Option<String>,
    /// Language tag for multi-audio formats, when present.
    #[serde(default)]
    pub language: Option<String>,
    /// Direct media URL. Kept in-process for Accelerated mode; never
    /// serialized out (signed URLs must not leak into logs/UI JSON).
    #[serde(default, skip_serializing)]
    pub url: Option<String>,
    /// Everything else the extractor reported.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl Format {
    /// Best-known byte size (exact or estimated).
    pub fn size_bytes(&self) -> Option<u64> {
        self.filesize.or(self.filesize_approx)
    }

    /// True when this format carries video.
    pub fn has_video(&self) -> bool {
        !matches!(self.vcodec.as_deref(), None | Some("none"))
    }

    /// True when this format carries audio.
    pub fn has_audio(&self) -> bool {
        !matches!(self.acodec.as_deref(), None | Some("none"))
    }
}

/// One subtitle/caption track entry.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Subtitle {
    /// Subtitle container (`vtt`, `srt`, `ttml`, …).
    #[serde(default)]
    pub ext: Option<String>,
    /// Track URL (kept in-process; not serialized out).
    #[serde(default, skip_serializing)]
    pub url: Option<String>,
    /// Display name, when reported.
    #[serde(default)]
    pub name: Option<String>,
    /// Everything else.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

/// One chapter.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Chapter {
    /// Start time in seconds.
    #[serde(default)]
    pub start_time: Option<f64>,
    /// End time in seconds.
    #[serde(default)]
    pub end_time: Option<f64>,
    /// Chapter title.
    #[serde(default)]
    pub title: Option<String>,
}

/// One playlist entry (flat-playlist probes carry these).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EntryInfo {
    /// Entry id.
    #[serde(default)]
    pub id: Option<String>,
    /// Entry title.
    #[serde(default)]
    pub title: Option<String>,
    /// Entry URL (page URL for flat entries).
    #[serde(default)]
    pub url: Option<String>,
    /// Duration in seconds, when known.
    #[serde(default)]
    pub duration: Option<f64>,
    /// Uploader/channel, when known.
    #[serde(default)]
    pub uploader: Option<String>,
    /// Everything else.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

/// Typed view of a `yt-dlp -J` probe (docs/06 section 4).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MediaInfo {
    /// Media/page id.
    #[serde(default)]
    pub id: Option<String>,
    /// Title.
    #[serde(default)]
    pub title: Option<String>,
    /// Uploader/channel name.
    #[serde(default)]
    pub uploader: Option<String>,
    /// Channel name (some extractors report `channel` instead).
    #[serde(default)]
    pub channel: Option<String>,
    /// Duration in seconds, when known.
    #[serde(default)]
    pub duration: Option<f64>,
    /// Primary thumbnail URL.
    #[serde(default)]
    pub thumbnail: Option<String>,
    /// Canonical page URL.
    #[serde(default)]
    pub webpage_url: Option<String>,
    /// Extractor name (`youtube`, `soundcloud`, …).
    #[serde(default)]
    pub extractor: Option<String>,
    /// Extractor key, when reported.
    #[serde(default)]
    pub extractor_key: Option<String>,
    /// Whether this is a live stream (still running). Some
    /// extractors (Dailymotion) emit explicit `null` here instead of
    /// `false`; treat null as false rather than failing the probe.
    #[serde(default, deserialize_with = "null_as_default")]
    pub is_live: bool,
    /// Age restriction (0 = none), when reported.
    #[serde(default)]
    pub age_limit: Option<f64>,
    /// Result type (`video`, `playlist`, `url`, …).
    #[serde(rename = "_type", default)]
    pub result_type: Option<String>,
    /// Available formats (video probes).
    #[serde(default, deserialize_with = "null_as_default")]
    pub formats: Vec<Format>,
    /// Manual subtitles by language.
    #[serde(default, deserialize_with = "null_as_default")]
    pub subtitles: serde_json::Map<String, Value>,
    /// Automatic captions by language.
    #[serde(default, deserialize_with = "null_as_default")]
    pub automatic_captions: serde_json::Map<String, Value>,
    /// Chapters, when reported.
    #[serde(default, deserialize_with = "null_as_default")]
    pub chapters: Vec<Chapter>,
    /// Playlist entries (playlist probes).
    #[serde(default, deserialize_with = "null_as_default")]
    pub entries: Vec<EntryInfo>,
    /// Number of formats (filled by `parse_probe`; kept for API compat).
    #[serde(default, deserialize_with = "null_as_default")]
    pub format_count: usize,
    /// Everything else the extractor reported.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl MediaInfo {
    /// True for playlist-shaped probes.
    pub fn is_playlist(&self) -> bool {
        self.result_type.as_deref() == Some("playlist") || !self.entries.is_empty()
    }
}

/// One `--progress-template` JSON line (docs/06 section 6).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Progress {
    /// Bytes downloaded so far, when reported.
    #[serde(default)]
    pub downloaded_bytes: Option<u64>,
    /// Total bytes (or estimate), when reported.
    #[serde(default)]
    pub total_bytes: Option<u64>,
    /// Current speed in bytes/sec, when reported.
    #[serde(default)]
    pub speed: Option<f64>,
    /// Seconds remaining, when reported.
    #[serde(default)]
    pub eta_seconds: Option<f64>,
    /// Fragment index within a fragmented download.
    #[serde(default)]
    pub fragment_index: Option<u64>,
    /// Total fragment count, when reported.
    #[serde(default)]
    pub fragment_count: Option<u64>,
    /// Current output file name, when reported.
    #[serde(default)]
    pub filename: Option<String>,
    /// yt-dlp status word (`downloading`, `finished`, …).
    #[serde(default)]
    pub status: Option<String>,
}

/// Some extractors report `format_id` as a bare number.
fn string_or_number<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.map(|v| match v {
        Value::String(s) => s,
        other => other.to_string(),
    }))
}

/// yt-dlp emits explicit `null` for absent values, collections
/// (`"chapters": null`) and scalars alike (`"is_live": null` from
/// Dailymotion); treat null as the type's default. Wrong-typed
/// values (e.g. `"is_live": "yes"`) still fail to deserialize.
/// All other probe scalars are `Option<…>`, which already maps
/// explicit null to `None`.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    let value = Option::<T>::deserialize(deserializer)?;
    Ok(value.unwrap_or_default())
}

/// Preset name → yt-dlp format selector (docs/06 section 5).
pub fn preset_selector(preset: &str) -> Option<&'static str> {
    Some(match preset {
        "best" => "bv*+ba/b",
        "1080p" => "bv*[height<=1080]+ba/b[height<=1080]/b[height<=1080]",
        "720p" => "bv*[height<=720]+ba/b[height<=720]/b[height<=720]",
        "audio" => "ba/b",
        "mp3" | "m4a" | "opus" => "ba/b",
        _ => return None,
    })
}

/// Preset name → audio-extraction format, for audio presets.
pub fn preset_audio_format(preset: &str) -> Option<&'static str> {
    Some(match preset {
        "mp3" => "mp3",
        "m4a" => "m4a",
        "opus" => "opus",
        _ => return None,
    })
}

/// Parses one `--progress-template` JSON line. Returns `None` for lines
/// that are not progress JSON (banners, warnings), which callers log.
pub fn parse_progress_line(line: &str) -> Option<Progress> {
    let cleaned = line.trim();
    // Our template prefixes lines with `download:` (see delegate.rs).
    // Only prefixed lines are progress; a bare JSON object from an
    // extractor/banner must not reset progress (C16).
    let cleaned = cleaned.strip_prefix("download:")?.trim();
    // Spike D finding: yt-dlp renders missing numeric fields (speed before
    // the first chunk, fragment_index/count on non-fragmented downloads)
    // as bare `NA`, which is not valid JSON. Rewrite only `:NA` in a
    // value position (followed by `,` or `}`), never inside strings.
    let fixed;
    let candidate = if cleaned.contains(":NA") {
        fixed = replace_na_values(cleaned);
        fixed.as_str()
    } else {
        cleaned
    };
    let value: Value = serde_json::from_str(candidate).ok()?;
    let object = value.as_object()?;
    if !object.contains_key("downloaded_bytes") && !object.contains_key("status") {
        return None;
    }
    serde_json::from_value(value).ok()
}

/// Rewrite bare `:NA` values to `:null` outside JSON strings only.
fn replace_na_values(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if in_string {
            out.push(byte as char);
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if byte == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        if text[i..].starts_with(":NA") && matches!(bytes.get(i + 3), Some(b',') | Some(b'}')) {
            out.push_str(":null");
            i += 3;
            continue;
        }
        // Push the full UTF-8 char, not a single byte.
        let ch_len = text[i..].chars().next().map_or(1, |c| c.len_utf8());
        out.push_str(&text[i..i + ch_len]);
        i += ch_len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_line_requires_prefix_and_shape() {
        assert!(parse_progress_line("{\"downloaded_bytes\":5}").is_none());
        assert!(parse_progress_line("download:{\"unrelated\":5}").is_none());
        let p = parse_progress_line(
            "download:{\"downloaded_bytes\":5,\"total_bytes\":NA,\"status\":\"downloading\"}",
        )
        .expect("progress");
        assert_eq!(p.downloaded_bytes, Some(5));
        assert_eq!(p.total_bytes, None);
    }

    #[test]
    fn progress_na_inside_string_is_kept() {
        let p = parse_progress_line("download:{\"downloaded_bytes\":1,\"status\":\"x:NA, y\"}")
            .expect("progress");
        assert_eq!(p.status.as_deref(), Some("x:NA, y"));
    }
}
