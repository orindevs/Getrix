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
    /// Computed by [`MediaInfo::annotate_formats`]: video, no audio.
    /// Picking this format alone downloads a silent video.
    #[serde(default)]
    pub video_only: bool,
    /// Computed: audio, no video.
    #[serde(default)]
    pub audio_only: bool,
    /// Computed: single file carrying both video and audio (the only
    /// kind downloadable without ffmpeg merging).
    #[serde(default)]
    pub combined: bool,
    /// Computed UI warning for this format, when picking it alone
    /// would surprise the user (e.g. silent video).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_warning: Option<String>,
    /// Everything else the extractor reported.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl Format {
    /// Best-known byte size (exact or estimated).
    pub fn size_bytes(&self) -> Option<u64> {
        self.filesize.or(self.filesize_approx)
    }

    /// True when this format carries video. yt-dlp codec semantics:
    /// `"none"` means the stream is absent; a missing codec means
    /// *unknown*, not absent (Instagram's combined `video_versions`
    /// formats report `acodec: null` when `has_audio` is true, and
    /// some combined formats carry no codec names at all). Unknown
    /// video codec + picture dimensions still means video.
    pub fn has_video(&self) -> bool {
        match self.vcodec.as_deref() {
            Some("none") => false,
            Some(_) => true,
            None => self.width.is_some() || self.height.is_some(),
        }
    }

    /// True when this format carries audio (same unknown-codec rule
    /// as [`Format::has_video`]: a combined file whose audio codec
    /// name is unknown still has audio; only `"none"` is silent).
    pub fn has_audio(&self) -> bool {
        match self.acodec.as_deref() {
            Some("none") => false,
            Some(_) => true,
            // Unknown audio codec on a format with picture is a
            // combined file (Instagram progressive). A format with
            // no picture and no codec names proves nothing.
            None => self.has_video(),
        }
    }

    /// Short-side pixel count — the number quality names use
    /// (1080×1920 portrait and 1920×1080 landscape are both
    /// "1080p"). `None` when the extractor reported no dimensions.
    pub fn quality_height(&self) -> Option<u64> {
        match (self.width, self.height) {
            (Some(w), Some(h)) => Some(w.min(h)),
            (Some(w), None) => Some(w),
            (None, Some(h)) => Some(h),
            (None, None) => None,
        }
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
    /// YouTube player client that won the probe (`default`, `tv`, …),
    /// remembered so the download re-extraction starts from a client
    /// known to work instead of re-hitting the bot wall. `None` for
    /// non-YouTube probes and cookie-fallback wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_player_client: Option<String>,
    /// Height of the best combined (video+audio single-file) format,
    /// computed by [`MediaInfo::annotate_formats`]. This is the real
    /// quality ceiling on Android without ffmpeg merging.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_combined_height: Option<u64>,
    /// Format id of that best combined format, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_combined_format_id: Option<String>,
    /// Everything else the extractor reported.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl MediaInfo {
    /// True for playlist-shaped probes.
    pub fn is_playlist(&self) -> bool {
        self.result_type.as_deref() == Some("playlist") || !self.entries.is_empty()
    }

    /// Fill the computed per-format flags/warnings and the
    /// best-combined summary. Idempotent; called by `parse_probe`
    /// and safe to call again before serializing to the UI.
    pub fn annotate_formats(&mut self) {
        let mut best: Option<(u64, Option<String>)> = None;
        for format in &mut self.formats {
            let (video, audio) = (format.has_video(), format.has_audio());
            format.video_only = video && !audio;
            format.audio_only = audio && !video;
            format.combined = video && audio;
            format.format_warning = if format.video_only {
                Some(
                    "Video only — no audio track. Downloading this format alone \
                     produces a silent video."
                        .into(),
                )
            } else if format.audio_only {
                Some("Audio only — no video track.".into())
            } else {
                None
            };
            if format.combined {
                let height = format.quality_height().unwrap_or(0);
                if best.as_ref().is_none_or(|(h, _)| height >= *h) {
                    best = Some((height, format.format_id.clone()));
                }
            }
        }
        self.best_combined_height = best.as_ref().map(|(h, _)| *h).filter(|h| *h > 0);
        self.best_combined_format_id = best.and_then(|(_, id)| id);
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
    /// Estimated total (Facebook/social often report only this).
    #[serde(default)]
    pub total_bytes_estimate: Option<u64>,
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
    /// Weighted overall percent (0..=100) across video+audio+merge
    /// phases, monotonic — never jumps backwards when the second
    /// stream starts or an estimate changes (1.0.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overall_percent: Option<f64>,
    /// Human phase: "Downloading video" / "Downloading audio" /
    /// "Merging" / "Finishing".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
}

/// Friendly website name for filenames ("Title - TikTok.mp4").
/// Host-based so it works before/without a probe; unknown hosts use
/// their registrable label, capitalised ("example.com" -> "Example").
pub fn site_name_for_url(url: &str) -> String {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', '?', '#', ':'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    const MAP: &[(&str, &str)] = &[
        ("tiktok.com", "TikTok"),
        ("instagram.com", "Instagram"),
        ("facebook.com", "Facebook"),
        ("fb.watch", "Facebook"),
        ("fb.com", "Facebook"),
        ("youtube.com", "YouTube"),
        ("youtu.be", "YouTube"),
        ("x.com", "X"),
        ("twitter.com", "X"),
        ("t.co", "X"),
        ("reddit.com", "Reddit"),
        ("redd.it", "Reddit"),
        ("pinterest.com", "Pinterest"),
        ("pin.it", "Pinterest"),
        ("vimeo.com", "Vimeo"),
        ("tumblr.com", "Tumblr"),
        ("imgur.com", "Imgur"),
        ("flickr.com", "Flickr"),
        ("flic.kr", "Flickr"),
        ("streamable.com", "Streamable"),
        ("archive.org", "Archive.org"),
        ("wikimedia.org", "Wikimedia"),
        ("rumble.com", "Rumble"),
        ("odysee.com", "Odysee"),
        ("lbry.tv", "Odysee"),
        ("linkedin.com", "LinkedIn"),
        ("lnkd.in", "LinkedIn"),
        ("snapchat.com", "Snapchat"),
        ("bsky.app", "Bluesky"),
        ("mastodon.social", "Mastodon"),
        ("mastodon.online", "Mastodon"),
        ("pixelfed.social", "Pixelfed"),
        ("giphy.com", "Giphy"),
        ("tenor.com", "Tenor"),
        ("9gag.com", "9GAG"),
        ("ifunny.co", "iFunny"),
        ("coub.com", "Coub"),
        ("likee.video", "Likee"),
        ("vk.com", "VK"),
        ("vkvideo.ru", "VK"),
        ("weibo.com", "Weibo"),
        ("douyin.com", "Douyin"),
        ("audius.co", "Audius"),
        ("threads.net", "Threads"),
        ("threads.com", "Threads"),
        ("soundcloud.com", "SoundCloud"),
        ("twitch.tv", "Twitch"),
        ("dailymotion.com", "Dailymotion"),
        ("bilibili.com", "Bilibili"),
    ];
    for (domain, name) in MAP {
        if host == *domain || host.ends_with(&format!(".{domain}")) {
            return (*name).to_string();
        }
    }
    let label = host.split('.').rev().nth(1).unwrap_or(host);
    let clean: String = label
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-')
        .collect();
    if clean.is_empty() {
        return "Web".to_string();
    }
    let mut chars = clean.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => "Web".to_string(),
    }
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
///
/// Video presets must never resolve to a lone video-only stream
/// (the Instagram "Best has no audio" bug class): `bv+ba` is a
/// video-only stream *merged with* the best audio-only stream, and
/// the `/b` fallback is a combined file. The old `bv*+ba` let the
/// video leg be any video-bearing format — including a combined
/// file (Instagram progressive formats report `acodec: null`) —
/// in which case yt-dlp drops the `+ba` leg and delivers that
/// single file instead of the best video merged with best audio.
/// `bv` requires a true video-only leg (`acodec: "none"`), so the
/// merge always happens when split streams exist.
///
/// Height caps are short-side caps: a 1080×1920 portrait reel is
/// "1080p" but its `height` is 1920, so a plain `[height<=1080]`
/// filter matches only the small renditions (or nothing). The
/// portrait alternative (`width<=cap, height>cap`) is tried first
/// so it wins over a small portrait rendition that also satisfies
/// the landscape filter; landscape formats never satisfy it. The
/// final `/bv+ba/b` keeps a stale preset (e.g. a saved 720p
/// default on a 360p-only video) downloading best-with-audio
/// instead of failing with "format not available" — the UI only
/// *offers* qualities the probe actually reported (see
/// [`quality_options`]), so this fallback is never a displayed lie.
pub fn preset_selector(preset: &str) -> Option<&'static str> {
    Some(match preset {
        "best" => "bv+ba/b",
        "1080p" => "bv[width<=1080][height>1080]+ba/b[width<=1080][height>1080]/bv[height<=1080]+ba/b[height<=1080]/bv+ba/b",
        "720p" => "bv[width<=720][height>720]+ba/b[width<=720][height>720]/bv[height<=720]+ba/b[height<=720]/bv+ba/b",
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

/// One preset as the UI should label it, given whether ffmpeg
/// merging/conversion is actually available on this platform.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PresetLabel {
    /// Preset id sent back to `media_download` (`best`, `720p`, …).
    pub id: &'static str,
    /// Honest short label.
    pub label: &'static str,
    /// One-line explanation of what will really be downloaded.
    pub hint: &'static str,
    /// Caveat the UI should surface, when the preset cannot deliver
    /// what its name suggests on this platform.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<&'static str>,
}

/// Honest preset labels (audit §1 route C). Without ffmpeg there is
/// no merging or audio conversion, so video presets are *combined
/// single-file* downloads — typically ≤360p muxed on YouTube,
/// whatever the height cap says — and audio presets keep the site's
/// original container. Labels must say so instead of promising
/// "1080p MP4" / "MP3".
pub fn preset_labels(ffmpeg_available: bool) -> Vec<PresetLabel> {
    if ffmpeg_available {
        return vec![
            PresetLabel {
                id: "best",
                label: "Best",
                hint: "Highest quality video with audio, merged",
                warning: None,
            },
            PresetLabel {
                id: "1080p",
                label: "1080p",
                hint: "Up to 1080p video with audio, merged",
                warning: None,
            },
            PresetLabel {
                id: "720p",
                label: "720p",
                hint: "Up to 720p video with audio, merged",
                warning: None,
            },
            PresetLabel {
                id: "audio",
                label: "Audio",
                hint: "Best audio track, original container",
                warning: None,
            },
            PresetLabel {
                id: "mp3",
                label: "MP3",
                hint: "Audio converted to MP3",
                warning: None,
            },
            PresetLabel {
                id: "m4a",
                label: "M4A",
                hint: "Audio converted to M4A",
                warning: None,
            },
            PresetLabel {
                id: "opus",
                label: "Opus",
                hint: "Audio converted to Opus",
                warning: None,
            },
        ];
    }
    const COMBINED_WARNING: Option<&str> = Some(
        "No merging on this device: this downloads the best single file that \
         already contains audio, which can be well below the cap (often 360p on YouTube).",
    );
    const AS_IS_WARNING: Option<&str> = Some(
        "No audio conversion on this device: the file keeps the site's original \
         audio format, whatever the preset name says.",
    );
    vec![
        PresetLabel {
            id: "best",
            label: "Best combined",
            hint: "Best single file with video and audio together",
            warning: COMBINED_WARNING,
        },
        PresetLabel {
            id: "1080p",
            label: "Up to 1080p combined",
            hint: "Best single file with audio, at most 1080p",
            warning: COMBINED_WARNING,
        },
        PresetLabel {
            id: "720p",
            label: "Up to 720p combined",
            hint: "Best single file with audio, at most 720p",
            warning: COMBINED_WARNING,
        },
        PresetLabel {
            id: "audio",
            label: "Audio (as-is)",
            hint: "Best audio track, original container",
            warning: None,
        },
        PresetLabel {
            id: "mp3",
            label: "MP3 (as-is audio)",
            hint: "Best audio track, original container — not converted to MP3",
            warning: AS_IS_WARNING,
        },
        PresetLabel {
            id: "m4a",
            label: "M4A (as-is audio)",
            hint: "Best audio track, original container — not converted to M4A",
            warning: AS_IS_WARNING,
        },
        PresetLabel {
            id: "opus",
            label: "Opus (as-is audio)",
            hint: "Best audio track, original container — not converted to Opus",
            warning: AS_IS_WARNING,
        },
    ]
}

/// Strip ANSI CSI escape sequences (colour/cursor) from a yt-dlp
/// output line. The Chaquopy Tee is not a TTY so colours should be
/// off, but a forced-colour environment must not break parsing.
pub fn strip_ansi(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('\u{1b}') {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // CSI: ESC '[' params... final byte 0x40..=0x7e.
            let mut peek = chars.clone();
            if peek.next() == Some('[') {
                chars = peek;
                for c2 in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c2) {
                        break;
                    }
                }
                continue;
            }
        }
        out.push(c);
    }
    std::borrow::Cow::Owned(out)
}

/// Strip yt-dlp's multiline status prefix ("1: ", "2: ", …) that
/// the fragment downloader puts in front of progress lines when
/// more than one stream reports progress at the same time.
pub fn strip_multiline_prefix(text: &str) -> &str {
    let digits = text.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && digits <= 2 && text[digits..].starts_with(": ") {
        text[digits + 2..].trim_start()
    } else {
        text
    }
}

/// One quality the probe actually offers, derived from the real
/// format list — the UI renders exactly these (plus nothing), so a
/// 360p-only video never shows fake 1080p/720p chips. `selector`
/// is a complete yt-dlp format selector that always carries audio
/// when the source has any: an explicit `video_id+audio_id` merge
/// pair, or a single combined format id.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct QualityOption {
    /// Stable option id: `best`, `q1080`, `q720`, …, `audio`.
    pub id: String,
    /// Display label (`Best · 1080p`, `720p60`, `Audio`).
    pub label: String,
    /// One-line detail (`1080×1920 · MP4 · with audio`).
    pub hint: String,
    /// Complete yt-dlp selector for this option.
    pub selector: String,
    /// Explicit format ids in `selector` (1 = combined, 2 = merge).
    pub format_ids: Vec<String>,
    /// True when `selector` merges separate video+audio streams
    /// (caller should pass `--merge-output-format mp4`).
    pub merge: bool,
    /// Short-side pixels (the "1080" in 1080p), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality_height: Option<u64>,
    /// Picture width of the chosen video format, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u64>,
    /// Picture height of the chosen video format, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u64>,
    /// Frames per second of the chosen video format, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// Total bytes (video + merged audio) when every leg is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// True when `size_bytes` includes an estimate.
    pub size_approx: bool,
    /// Legacy preset this option corresponds to (`best`/`1080p`/
    /// `720p`/`audio`), for matching a saved default quality.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<&'static str>,
    /// True for the audio-only option.
    pub audio_only: bool,
}

/// Rank key for choosing between formats of one quality group:
/// higher fps, then higher bitrate, then larger file wins.
fn format_rank(f: &Format) -> (u64, u64, u64) {
    (
        f.fps.map(|v| v.round() as u64).unwrap_or(0),
        f.tbr.or(f.vbr).map(|v| v.round() as u64).unwrap_or(0),
        f.size_bytes().unwrap_or(0),
    )
}

/// Derive the real quality list from a probe. Rules:
/// - group video formats by short-side height (portrait-aware);
/// - a group is offered only if it can be delivered *with audio*:
///   a combined format, or (ffmpeg available) a video-only format
///   merged with the best audio-only format. Without ffmpeg only
///   combined groups appear — never a silent video-only pick;
/// - if the source has no audio at all, video-only groups are
///   offered with an honest "no audio track" hint;
/// - the top group is `Best · <height>p`, the rest `<height>p`
///   (with an fps suffix at ≥48 fps); an `Audio` option is added
///   when any audio stream exists.
pub fn quality_options(info: &MediaInfo, ffmpeg_available: bool) -> Vec<QualityOption> {
    let usable: Vec<&Format> = info
        .formats
        .iter()
        .filter(|f| {
            f.format_id.is_some()
                && f.format_note.as_deref() != Some("storyboard")
                && f.ext.as_deref() != Some("mhtml")
        })
        .collect();
    let best_audio = usable
        .iter()
        .filter(|f| f.has_audio() && !f.has_video())
        .max_by_key(|f| {
            (
                f.abr.or(f.tbr).map(|v| v.round() as u64).unwrap_or(0),
                f.size_bytes().unwrap_or(0),
            )
        })
        .copied();
    let any_audio = usable.iter().any(|f| f.has_audio());

    // Group video formats by short-side height, best first.
    let mut groups: Vec<(u64, Vec<&Format>)> = Vec::new();
    for f in usable.iter().filter(|f| f.has_video()) {
        let key = f.quality_height().unwrap_or(0);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, list)) => list.push(f),
            None => groups.push((key, vec![f])),
        }
    }
    groups.sort_by_key(|(k, _)| std::cmp::Reverse(*k));

    let mut options: Vec<QualityOption> = Vec::new();
    for (key, list) in &groups {
        let combined = list
            .iter()
            .filter(|f| f.has_audio())
            .max_by_key(|f| format_rank(f))
            .copied();
        let video_only = list
            .iter()
            .filter(|f| !f.has_audio())
            .max_by_key(|f| format_rank(f))
            .copied();
        // Prefer the merged pair only when its video leg is
        // actually better than the combined file; a combined file
        // needs no merge and cannot lose its audio.
        let merged = match (video_only, best_audio) {
            (Some(v), Some(a)) if ffmpeg_available => {
                let better = combined.is_none_or(|c| {
                    v.tbr.unwrap_or(0.0) > c.tbr.unwrap_or(0.0)
                        || (v.tbr.is_none() && c.tbr.is_none() && format_rank(v) > format_rank(c))
                });
                better.then_some((v, a))
            }
            _ => None,
        };
        let (video, audio_leg) = match (merged, combined, video_only) {
            (Some((v, a)), _, _) => (v, Some(a)),
            (None, Some(c), _) => (c, None),
            // No audio anywhere on this source: offer the video
            // honestly instead of offering nothing.
            (None, None, Some(v)) if !any_audio => (v, None),
            _ => continue,
        };
        let video_id = video.format_id.clone().unwrap_or_default();
        let (selector, format_ids, merge) = match audio_leg {
            Some(a) => {
                let audio_id = a.format_id.clone().unwrap_or_default();
                (
                    format!("{video_id}+{audio_id}"),
                    vec![video_id, audio_id],
                    true,
                )
            }
            None => (video_id.clone(), vec![video_id], false),
        };
        let size_bytes = match (video.size_bytes(), audio_leg) {
            (Some(v), Some(a)) => a.size_bytes().map(|s| v.saturating_add(s)),
            (Some(v), None) => Some(v),
            _ => None,
        };
        let size_approx = video.filesize.is_none()
            || audio_leg.is_some_and(|a| a.filesize.is_none() && a.size_bytes().is_some());
        let fps_suffix = video
            .fps
            .filter(|fps| *fps >= 48.0)
            .map(|fps| format!("{}", fps.round() as u64))
            .unwrap_or_default();
        let base_label = if *key > 0 {
            format!("{key}p{fps_suffix}")
        } else {
            "Video".to_string()
        };
        let is_best = options.is_empty();
        let label = if is_best {
            format!("Best · {base_label}")
        } else {
            base_label
        };
        let dims = match (video.width, video.height) {
            (Some(w), Some(h)) => format!("{w}×{h} · "),
            _ => String::new(),
        };
        let ext = video
            .ext
            .as_deref()
            .map(|e| format!("{} · ", e.to_ascii_uppercase()))
            .unwrap_or_default();
        let audio_note = if merge {
            "video + audio, merged"
        } else if video.has_audio() {
            "with audio"
        } else {
            "no audio track on this site"
        };
        options.push(QualityOption {
            id: if is_best {
                "best".to_string()
            } else {
                format!("q{key}")
            },
            label,
            hint: format!("{dims}{ext}{audio_note}"),
            selector,
            format_ids,
            merge,
            quality_height: (*key > 0).then_some(*key),
            width: video.width,
            height: video.height,
            fps: video.fps,
            size_bytes,
            size_approx,
            preset: if is_best {
                Some("best")
            } else if *key == 1080 {
                Some("1080p")
            } else if *key == 720 {
                Some("720p")
            } else {
                None
            },
            audio_only: false,
        });
    }

    if let Some(audio) = best_audio {
        let id = audio.format_id.clone().unwrap_or_default();
        let bitrate = audio
            .abr
            .or(audio.tbr)
            .map(|v| format!("{} kbps · ", v.round() as u64))
            .unwrap_or_default();
        let ext = audio
            .ext
            .as_deref()
            .map(|e| e.to_ascii_uppercase())
            .unwrap_or_else(|| "Audio".to_string());
        options.push(QualityOption {
            id: "audio".to_string(),
            label: "Audio".to_string(),
            hint: format!("{bitrate}{ext} · audio only"),
            selector: id.clone(),
            format_ids: vec![id],
            merge: false,
            quality_height: None,
            width: None,
            height: None,
            fps: None,
            size_bytes: audio.size_bytes(),
            size_approx: audio.filesize.is_none() && audio.size_bytes().is_some(),
            preset: Some("audio"),
            audio_only: true,
        });
    } else if any_audio && !options.is_empty() {
        // Audio exists only inside combined files: `ba/b` still
        // delivers it (best combined as the fallback leg).
        options.push(QualityOption {
            id: "audio".to_string(),
            label: "Audio".to_string(),
            hint: "Audio only".to_string(),
            selector: "ba/b".to_string(),
            format_ids: Vec::new(),
            merge: false,
            quality_height: None,
            width: None,
            height: None,
            fps: None,
            size_bytes: None,
            size_approx: false,
            preset: Some("audio"),
            audio_only: true,
        });
    }
    options
}

/// Parses one `--progress-template` JSON line. Returns `None` for lines
/// that are not progress JSON (banners, warnings), which callers log.
pub fn parse_progress_line(line: &str) -> Option<Progress> {
    let cleaned = strip_ansi(line.trim());
    // yt-dlp's multiline status printer prefixes progress lines
    // with "<n>: " when several fragment streams report at once
    // (video+audio, `--concurrent-fragments`): "1: download:{...}".
    // Requiring the line to START with "download:" dropped every
    // such line, so fragmented downloads (Instagram/TikTok) sat
    // at 0% "Checking link" until they finished. Strip that
    // prefix (digits + ": ") before matching.
    let cleaned = strip_multiline_prefix(cleaned.trim());
    // Our template prefixes lines with `download:` (see delegate.rs).
    // Also accept the bare-JSON form: yt-dlp strips the template
    // type prefix, and older builds emitted exactly that — the
    // shape check below (downloaded_bytes + status, known keys
    // only) keeps extractor/banner JSON from resetting progress.
    let cleaned = cleaned.strip_prefix("download:").unwrap_or(cleaned).trim();
    if !cleaned.starts_with('{') {
        return None;
    }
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
    const PROGRESS_KEYS: &[&str] = &[
        "downloaded_bytes",
        "total_bytes",
        "total_bytes_estimate",
        "speed",
        "eta_seconds",
        "fragment_index",
        "fragment_count",
        "filename",
        "status",
        "overall_percent",
        "phase",
    ];
    if !object.contains_key("downloaded_bytes")
        || !matches!(
            object.get("status").and_then(|s| s.as_str()),
            Some("downloading" | "finished" | "error")
        )
        || !object.keys().all(|k| PROGRESS_KEYS.contains(&k.as_str()))
    {
        return None;
    }
    let mut progress: Progress = serde_json::from_value(value).ok()?;
    if progress.total_bytes.is_none() {
        progress.total_bytes = progress.total_bytes_estimate;
    }
    Some(progress)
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
        // Bare JSON without the full progress shape is not progress.
        assert!(parse_progress_line("{\"downloaded_bytes\":5}").is_none());
        assert!(parse_progress_line("download:{\"unrelated\":5}").is_none());
        // Bare progress JSON (yt-dlp strips the template type
        // prefix) parses; this was the Instagram 0% root cause.
        let p = parse_progress_line(
            "{\"downloaded_bytes\":1024,\"total_bytes\":1949801,\"total_bytes_estimate\":NA,\"speed\":NA,\"eta_seconds\":NA,\"fragment_index\":NA,\"fragment_count\":NA,\"status\":\"downloading\"}",
        )
        .expect("bare progress");
        assert_eq!(p.downloaded_bytes, Some(1024));
        assert_eq!(p.total_bytes, Some(1949801));
        let p = parse_progress_line(
            "download:{\"downloaded_bytes\":5,\"total_bytes\":NA,\"status\":\"downloading\"}",
        )
        .expect("progress");
        assert_eq!(p.downloaded_bytes, Some(5));
        assert_eq!(p.total_bytes, None);
        // Facebook/social often report only an estimate: it must become
        // the total so %/ETA show instead of indeterminate loading.
        let p = parse_progress_line(
            "download:{\"downloaded_bytes\":50,\"total_bytes\":NA,\"total_bytes_estimate\":200,\"speed\":10.0,\"eta_seconds\":15,\"status\":\"downloading\"}",
        )
        .expect("progress");
        assert_eq!(p.total_bytes, Some(200));
        assert_eq!(p.speed, Some(10.0));
        assert_eq!(p.eta_seconds, Some(15.0));
    }

    #[test]
    fn preset_labels_are_honest_without_ffmpeg() {
        let labels = preset_labels(false);
        let best = labels.iter().find(|p| p.id == "best").unwrap();
        assert_eq!(best.label, "Best combined");
        assert!(best.warning.is_some());
        let mp3 = labels.iter().find(|p| p.id == "mp3").unwrap();
        assert!(mp3.label.contains("as-is"), "{}", mp3.label);
        assert!(mp3.warning.is_some());
        // With ffmpeg the plain names are truthful again.
        let labels = preset_labels(true);
        assert_eq!(labels[0].label, "Best");
        assert!(labels.iter().all(|p| p.warning.is_none()));
    }

    #[test]
    fn annotate_formats_flags_video_only_and_best_combined() {
        let mut info = MediaInfo {
            formats: vec![
                Format {
                    format_id: Some("137".into()),
                    height: Some(1080),
                    vcodec: Some("avc1".into()),
                    acodec: Some("none".into()),
                    ..Format::default()
                },
                Format {
                    format_id: Some("18".into()),
                    height: Some(360),
                    vcodec: Some("avc1".into()),
                    acodec: Some("mp4a".into()),
                    ..Format::default()
                },
                Format {
                    format_id: Some("140".into()),
                    vcodec: Some("none".into()),
                    acodec: Some("mp4a".into()),
                    ..Format::default()
                },
            ],
            ..MediaInfo::default()
        };
        info.annotate_formats();
        assert!(info.formats[0].video_only);
        assert!(info.formats[0]
            .format_warning
            .as_deref()
            .is_some_and(|w| w.contains("silent")));
        assert!(info.formats[1].combined);
        assert!(info.formats[2].audio_only);
        assert_eq!(info.best_combined_height, Some(360));
        assert_eq!(info.best_combined_format_id.as_deref(), Some("18"));
    }

    #[test]
    fn progress_line_with_multiline_prefix_parses() {
        // Fragmented video+audio downloads: yt-dlp's multiline
        // printer prefixes each stream's progress with "1: "/"2: ".
        // Dropping these left Instagram/TikTok at 0% "Checking link".
        for line in [
            "1: download:{\"downloaded_bytes\":50,\"total_bytes\":200,\"speed\":10.0,\"eta_seconds\":15,\"status\":\"downloading\"}",
            "2: download:{\"downloaded_bytes\":50,\"total_bytes\":200,\"status\":\"downloading\"}",
            "\u{1b}[0;94m1: download:{\"downloaded_bytes\":50,\"total_bytes\":200,\"status\":\"downloading\"}\u{1b}[0m",
        ] {
            let p = parse_progress_line(line).expect("prefixed progress");
            assert_eq!(p.downloaded_bytes, Some(50));
            assert_eq!(p.total_bytes, Some(200));
        }
        // A bare number prefix on a banner is not progress.
        assert!(parse_progress_line("1: [download] Destination: x.mp4").is_none());
    }

    fn fmt(
        id: &str,
        w: Option<u64>,
        h: Option<u64>,
        vcodec: Option<&str>,
        acodec: Option<&str>,
    ) -> Format {
        Format {
            format_id: Some(id.into()),
            ext: Some("mp4".into()),
            width: w,
            height: h,
            vcodec: vcodec.map(str::to_owned),
            acodec: acodec.map(str::to_owned),
            ..Format::default()
        }
    }

    #[test]
    fn preset_selectors_never_resolve_to_silent_video() {
        // Every video preset is merge-or-combined, never `bv*`
        // (unknown-codec leg can drop the audio) and never a lone
        // video-only stream.
        for preset in ["best", "1080p", "720p"] {
            let sel = preset_selector(preset).unwrap();
            assert!(!sel.contains("bv*"), "{preset}: {sel}");
            for alt in sel.split('/') {
                assert!(
                    alt.contains("+ba") || alt.starts_with('b'),
                    "{preset} alternative {alt} could be silent"
                );
            }
        }
        assert_eq!(preset_selector("best"), Some("bv+ba/b"));
        // Portrait caps: width leg first so 1080x1920 wins over a
        // small portrait rendition under the height filter.
        assert!(preset_selector("1080p")
            .unwrap()
            .starts_with("bv[width<=1080][height>1080]+ba/"));
    }

    #[test]
    fn quality_options_instagram_dash_plus_combined() {
        // Instagram shape: DASH video-only + audio-only, plus
        // progressive combined with acodec=null (has_audio true).
        let mut dash_v = fmt(
            "dash-v1080",
            Some(1080),
            Some(1920),
            Some("avc1"),
            Some("none"),
        );
        dash_v.tbr = Some(4500.0);
        dash_v.filesize = Some(9_000_000);
        let mut dash_v720 = fmt(
            "dash-v720",
            Some(720),
            Some(1280),
            Some("avc1"),
            Some("none"),
        );
        dash_v720.tbr = Some(2200.0);
        dash_v720.filesize_approx = Some(4_500_000);
        let mut dash_a = fmt("dash-a", None, None, Some("none"), Some("mp4a"));
        dash_a.abr = Some(128.0);
        dash_a.filesize = Some(300_000);
        let mut prog = fmt("prog720", Some(720), Some(1280), Some("avc1"), None);
        prog.tbr = Some(1800.0);
        prog.filesize = Some(4_000_000);
        let info = MediaInfo {
            formats: vec![prog, dash_a, dash_v720, dash_v],
            ..MediaInfo::default()
        };
        // Unknown acodec on a combined file is audio, not silence.
        assert!(info.formats[0].has_audio());
        assert!(info.formats[0].has_video());

        let options = quality_options(&info, true);
        let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Best · 1080p", "720p", "Audio"]);
        // Best merges the DASH pair explicitly — audio guaranteed.
        assert_eq!(options[0].selector, "dash-v1080+dash-a");
        assert!(options[0].merge);
        assert_eq!(options[0].size_bytes, Some(9_300_000));
        assert_eq!(options[0].quality_height, Some(1080));
        // 720 group: merged DASH video beats the combined file on
        // bitrate, size includes the audio leg and is approximate.
        assert_eq!(options[1].selector, "dash-v720+dash-a");
        assert_eq!(options[1].size_bytes, Some(4_800_000));
        assert!(options[1].size_approx);
        assert_eq!(options[1].preset, Some("720p"));
        assert_eq!(options[2].selector, "dash-a");
        assert!(options[2].audio_only);

        // Without ffmpeg only the combined 720p group is offered —
        // no silent DASH pick, no fake 1080p.
        let options = quality_options(&info, false);
        let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Best · 720p", "Audio"]);
        assert_eq!(options[0].selector, "prog720");
        assert!(!options[0].merge);
    }

    #[test]
    fn quality_options_no_fake_qualities() {
        // 360p-only source: only Best · 360p (+ Audio), never
        // invented 1080p/720p/480p entries.
        let info = MediaInfo {
            formats: vec![
                fmt("v360", Some(640), Some(360), Some("avc1"), Some("none")),
                fmt("a1", None, None, Some("none"), Some("mp4a")),
            ],
            ..MediaInfo::default()
        };
        let options = quality_options(&info, true);
        let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Best · 360p", "Audio"]);
        assert_eq!(options[0].selector, "v360+a1");

        // Silent source (no audio anywhere): offered honestly.
        let info = MediaInfo {
            formats: vec![fmt(
                "v720",
                Some(1280),
                Some(720),
                Some("avc1"),
                Some("none"),
            )],
            ..MediaInfo::default()
        };
        let options = quality_options(&info, true);
        assert_eq!(options.len(), 1);
        assert!(options[0].hint.contains("no audio track"));
        assert_eq!(options[0].selector, "v720");
    }

    #[test]
    fn progress_na_inside_string_is_kept() {
        let p = parse_progress_line(
            "download:{\"downloaded_bytes\":1,\"filename\":\"x:NA, y\",\"status\":\"downloading\"}",
        )
        .expect("progress");
        assert_eq!(p.filename.as_deref(), Some("x:NA, y"));
    }
}
