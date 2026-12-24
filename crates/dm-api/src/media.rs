//! Media command dispatch (docs/06): `media_*` and `components_*`
//! commands routed here from `dispatch_command`. Behind the
//! `media-ytdlp` build flag (docs/06 section 11) — store builds that
//! must not ship media support build with `--no-default-features`.
//!
//! The extension pill sends `media_probe { url, preset, open_picker }`
//! (docs/05 section 11.3). A concrete preset (best/1080p/720p/audio…)
//! probes *and* starts the Delegate download; `more` (or no preset)
//! probes only, for the format picker.

use dm_core::DmError;

/// Global defaults applied to media probe/download when the request
/// does not specify its own: the configured proxy (Settings) and
/// the Android in-app-login cookies file (`--cookies`). Explicit
/// per-request `proxy` / cookie fields always win.
#[derive(Debug, Clone, Default)]
pub struct MediaDefaults {
    /// Validated proxy URL, when configured.
    pub proxy: Option<String>,
    /// App-private Netscape cookies file from in-app login.
    pub cookies_file: Option<std::path::PathBuf>,
    /// `media_speed_limit_bps` setting: yt-dlp `--limit-rate`
    /// bytes/sec for new media jobs; 0 = unlimited. A per-request
    /// `speed_limit_bps` field overrides it.
    pub speed_limit_bps: u64,
    /// `ui_private_mode` setting: default for new media jobs when
    /// the request carries no explicit `private` field.
    pub private_mode: bool,
}
#[cfg(feature = "media-ytdlp")]
use serde_json::json;
use serde_json::Value;
#[cfg(feature = "media-ytdlp")]
use std::path::PathBuf;
#[cfg(feature = "media-ytdlp")]
use std::sync::OnceLock;

#[cfg(feature = "media-ytdlp")]
mod inner {
    use super::*;
    use dm_media::components::ComponentKind;
    use dm_media::error::ErrorKind;
    use dm_media::probe::{CookiesMode, JsRuntime, ProbeOptions};
    use dm_media::{
        classify_link, preset_audio_format, preset_labels, preset_selector, quality_options,
        JobSpec, LinkKind, MediaError, MediaManager,
    };

    static MEDIA: OnceLock<MediaManager> = OnceLock::new();

    /// Process-wide media manager (components under `<data>/components`).
    pub fn media_manager() -> &'static MediaManager {
        MEDIA.get_or_init(|| MediaManager::new(crate::default_data_dir().join("components")))
    }

    /// Seed one bundled tool into the registry when it is missing.
    fn seed_one(mgr: &MediaManager, dir: &std::path::Path, tool: &Value) -> bool {
        let Some(name) = tool.get("name").and_then(Value::as_str) else {
            return false;
        };
        let Some(kind) = ComponentKind::from_name(name) else {
            return false;
        };
        if mgr.components.installed(kind).is_some() {
            return false;
        }
        let (Some(version), Some(file), Some(sha)) = (
            tool.get("version").and_then(Value::as_str),
            tool.get("file").and_then(Value::as_str),
            tool.get("sha256").and_then(Value::as_str),
        ) else {
            return false;
        };
        // A26: manifest file must be a single component under `dir`.
        if file.is_empty()
            || file.contains('/')
            || file.contains('\\')
            || file == "."
            || file == ".."
        {
            return false;
        }
        let Ok(bytes) = std::fs::read(dir.join(file)) else {
            return false;
        };
        match mgr
            .components
            .install_bytes(kind, version, &bytes, sha, "stable")
        {
            Ok(_) => {
                eprintln!("getrix: seeded bundled {name} {version}");
                true
            }
            Err(e) => {
                eprintln!("getrix: seeding bundled {name} failed: {e:?}");
                false
            }
        }
    }

    /// Read `<dir>/manifest.json` and seed every tool listed there that
    /// is not already installed. Returns the number of tools seeded.
    pub fn seed_bundled_tools(mgr: &MediaManager, dir: &std::path::Path) -> usize {
        let Ok(text) = std::fs::read_to_string(dir.join("manifest.json")) else {
            return 0;
        };
        let Ok(manifest) = serde_json::from_str::<Value>(&text) else {
            eprintln!("getrix: bundled media-tools manifest is unreadable");
            return 0;
        };
        let Some(tools) = manifest.get("tools").and_then(Value::as_array) else {
            return 0;
        };
        tools.iter().filter(|tool| seed_one(mgr, dir, tool)).count()
    }

    /// Seed against the process-wide manager (startup path).
    pub fn seed_bundled_tools_default(dir: &std::path::Path) -> usize {
        seed_bundled_tools(media_manager(), dir)
    }

    /// Install every component without a usable managed binary:
    /// latest upstream release, checksum-verified (docs/06 §2). The
    /// tools are not bundled, so a background startup thread calls
    /// this while onboarding is on screen, and the retry thread calls
    /// it again until everything is present. A system copy on PATH
    /// does not suppress the managed install: only the managed copy
    /// is guaranteed current and auto-updated (resolve prefers it).
    /// Returns how many components this call installed.
    pub fn ensure_missing_components() -> usize {
        let mgr = media_manager();
        let mut installed = 0;
        for kind in ComponentKind::all() {
            if mgr.components.binary_path(kind).is_some() {
                continue; // managed copy already usable
            }
            if kind == ComponentKind::Ffmpeg && !cfg!(windows) {
                continue; // v1: remote ffmpeg install is Windows-only
            }
            match mgr.components.install_if_missing(kind, "stable") {
                Ok(c) => {
                    eprintln!(
                        "getrix: installed {} {} from the network",
                        kind.name(),
                        c.version.as_deref().unwrap_or("?")
                    );
                    installed += 1;
                }
                Err(e) => eprintln!("getrix: online install of {} failed: {e:?}", kind.name()),
            }
        }
        installed
    }

    /// True when every component the background bootstrap can install
    /// has a usable managed binary (ffmpeg is Windows-only remotely).
    pub fn media_components_ready() -> bool {
        if cfg!(target_os = "ios") {
            return true; // native extractor, no components
        }
        if cfg!(target_os = "android") {
            return true;
        } // bundled Chaquopy yt-dlp
        let mgr = media_manager();
        ComponentKind::all().into_iter().all(|kind| {
            (kind == ComponentKind::Ffmpeg && !cfg!(windows))
                || mgr.components.binary_path(kind).is_some()
        })
    }

    fn err(code: &str, message: impl Into<String>) -> DmError {
        DmError::new(code, message)
    }

    /// Map a media-engine error onto the wire `DmError` shape. The
    /// taxonomy kind becomes the code (e.g. `no_js_runtime`, which the
    /// extension pill special-cases per docs/05 §11.3).
    fn map_err(e: MediaError) -> DmError {
        if matches!(e, MediaError::WriterStillRunning) {
            return DmError {
                code: "busy".into(),
                message: e.to_string(),
                retryable: true,
                hint: Some("Wait for the previous download to stop, then resume".into()),
            };
        }
        // Surface the last (already redacted) yt-dlp ERROR line so
        // generic failures are diagnosable instead of a dead end.
        let detail = match &e {
            MediaError::Exit { stderr, .. } => stderr
                .lines()
                .rev()
                .find(|l| l.contains("ERROR"))
                .map(|l| l.trim().chars().take(300).collect::<String>()),
            _ => None,
        };
        match e.kind() {
            Some(kind) => DmError {
                code: kind.code().to_string(),
                message: match &detail {
                    Some(d) if kind == ErrorKind::Generic => {
                        format!("{} ({d})", kind.message())
                    }
                    _ => kind.message().to_string(),
                },
                retryable: kind.retryable(),
                hint: Some(kind.action().to_string()),
            },
            None => match e {
                MediaError::Spawn(s) | MediaError::Io(s) | MediaError::Http(s) => {
                    err("media_error", s)
                }
                MediaError::BadProbe(s) => err("bad_probe", s),
                MediaError::NotFound(id) => err("not_found", format!("unknown media job: {id}")),
                MediaError::InvalidSpec(s) => err("invalid", s),
                _ => err("media_error", "media operation failed"),
            },
        }
    }

    fn req_str(p: &Value, key: &str) -> Result<String, DmError> {
        p.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| err("invalid", format!("missing or non-string field: {key}")))
    }

    fn opt_str(p: &Value, key: &str) -> Option<String> {
        p.get(key).and_then(Value::as_str).map(str::to_owned)
    }

    fn cookies_from(p: &Value, defaults: &MediaDefaults) -> CookiesMode {
        if let Some(header) = opt_str(p, "cookie_header") {
            return CookiesMode::Header(header);
        }
        if let Some(file) = opt_str(p, "cookies_file") {
            return CookiesMode::File(PathBuf::from(file));
        }
        if opt_str(p, "cookies_mode").as_deref() == Some("browser") {
            let browser = opt_str(p, "browser").unwrap_or_else(|| "chrome".into());
            return CookiesMode::Browser(browser);
        }
        // In-app login session (Android WebView export): the whole
        // point is that probe/download just use it.
        if let Some(file) = &defaults.cookies_file {
            return CookiesMode::File(file.clone());
        }
        CookiesMode::None
    }

    fn proxy_from(p: &Value, defaults: &MediaDefaults) -> Option<String> {
        opt_str(p, "proxy").or_else(|| defaults.proxy.clone())
    }

    fn output_dir(p: &Value) -> PathBuf {
        let dir = opt_str(p, "output_dir")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::default_data_dir().join("downloads"));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn resolve_ytdlp() -> Result<PathBuf, DmError> {
        if cfg!(target_os = "ios") {
            return Ok(PathBuf::from("native-extractor"));
        }
        if cfg!(target_os = "android") {
            // Sentinel: execution goes through the Chaquopy JNI bridge.
            return Ok(PathBuf::from("chaquopy-yt-dlp"));
        }
        media_manager()
            .components
            .resolve_binary(ComponentKind::YtDlp)
            .ok_or_else(|| DmError {
                code: "components_missing".into(),
                message: ErrorKind::NoBinary.message().to_string(),
                retryable: false,
                hint: Some(
                    "Install video tools in Settings > Video tools, or install yt-dlp on PATH"
                        .into(),
                ),
            })
    }

    /// JS runtime for YouTube challenges: bundled QuickJS
    /// (`libqjs.so`, full flavor only) on Android, managed Deno on
    /// desktop. Play flavor resolves to None (no qjs shipped).
    fn resolve_js_runtime() -> Option<JsRuntime> {
        #[cfg(target_os = "android")]
        {
            dm_media::android::quickjs_runtime()
        }
        #[cfg(not(target_os = "android"))]
        {
            media_manager()
                .components
                .resolve_binary(ComponentKind::Deno)
                .map(JsRuntime::Deno)
        }
    }

    /// ffmpeg for yt-dlp `--ffmpeg-location`: the bundled LGPL
    /// `libffmpeg.so` on Android (both flavors; `None` on x86_64 /
    /// when the build script was skipped, keeping the honest
    /// no-ffmpeg downgrade), managed/system ffmpeg on desktop.
    fn resolve_ffmpeg() -> Option<PathBuf> {
        #[cfg(target_os = "android")]
        {
            dm_media::android::ffmpeg_location()
        }
        #[cfg(not(target_os = "android"))]
        {
            media_manager()
                .components
                .resolve_binary(ComponentKind::Ffmpeg)
        }
    }

    fn build_spec(p: &Value, url: &str, selector: &str, defaults: &MediaDefaults) -> JobSpec {
        let mgr = media_manager();
        let mut spec = JobSpec::new(url, selector, output_dir(p));
        spec.cookies = cookies_from(p, defaults);
        // Extension "Send cookies" consent: download with the user's
        // own signed-in browser session (local yt-dlp read) so a
        // probe that passed via the cookie fallback also downloads.
        if spec.cookies == CookiesMode::None {
            if let Some(browser) = opt_str(p, "browser_cookies") {
                spec.cookies = CookiesMode::Browser(browser);
            }
        }
        spec.proxy = proxy_from(p, defaults);
        spec.speed_limit_bps = p
            .get("speed_limit_bps")
            .and_then(Value::as_u64)
            .filter(|n| *n <= 1_000_000_000_000)
            .unwrap_or(defaults.speed_limit_bps);
        spec.private = p
            .get("private")
            .and_then(Value::as_bool)
            .unwrap_or(defaults.private_mode);
        spec.js_runtime = resolve_js_runtime();
        spec.ffmpeg_location = resolve_ffmpeg();
        if let Some(preset) = opt_str(p, "preset") {
            spec.audio_format = preset_audio_format(&preset).map(str::to_owned);
        }
        spec.merge_output_format = opt_str(p, "merge_output_format");
        spec.embed_thumbnail = p
            .get("embed_thumbnail")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        spec.split_chapters = p
            .get("split_chapters")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        spec.sponsorblock = p
            .get("sponsorblock")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // Filename template: preset ids only, never a raw template
        // from the caller (path-traversal safe by construction).
        // Default (1.0.4): "Title - TikTok.mp4" — title + website.
        let site = dm_media::site_name_for_url(url);
        spec.site_name = Some(site.clone());
        spec.output_template = match opt_str(p, "output_template").as_deref() {
            Some("title") => "%(title)s.%(ext)s".into(),
            Some("channel_title") => "%(channel,uploader)s - %(title)s.%(ext)s".into(),
            Some("date_title") => "%(upload_date)s - %(title)s.%(ext)s".into(),
            Some("title_id") => "%(title)s [%(id)s].%(ext)s".into(),
            _ => format!("%(title)s - {site}.%(ext)s"),
        };
        // Title/thumbnail: explicit payload (quick sheet / in-app
        // probe) wins, else a cached probe of the same URL.
        let cached = mgr.cached_probe_meta(url);
        spec.title = opt_str(p, "title")
            .filter(|s| !s.trim().is_empty() && s.len() <= 512)
            .or_else(|| cached.as_ref().and_then(|(title, _)| title.clone()));
        spec.thumbnail = opt_str(p, "thumbnail")
            .filter(|s| s.len() <= 4096 && (s.starts_with("https://") || s.starts_with("http://")))
            .or_else(|| cached.as_ref().and_then(|(_, thumb)| thumb.clone()));
        spec.embed_subtitles = p
            .get("embed_subtitles")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        spec.subtitle_format = opt_str(p, "subtitle_format");
        // Probe-winning YouTube client: explicit payload wins, else
        // the client remembered from the last probe of this URL.
        spec.player_client =
            opt_str(p, "player_client").or_else(|| mgr.remembered_player_client(url));
        spec.write_subtitles = p
            .get("write_subtitles")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if let Some(langs) = p.get("subtitle_langs").and_then(Value::as_array) {
            spec.subtitle_langs = langs
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
        }
        spec
    }

    /// Drop signed-URL carriers from probe JSON before it crosses the
    /// API boundary. Typed `Format.url` is already skip-serialized;
    /// this removes the same keys from the flattened `extra`
    /// passthrough (`requested_downloads`, `manifest_url`,
    /// `http_headers`) while keeping typed fields like playlist
    /// entry page URLs.
    fn scrub_signed_urls(value: &mut Value) {
        // A26: recursive denylist at any depth. `entries[].url` is a
        // page URL the picker needs and is kept; every other `url`
        // (signed media/manifest/thumbnail carriers) is dropped.
        fn scrub(value: &mut Value, keep_url: bool) {
            match value {
                Value::Object(map) => {
                    // NOTE (1.0.4): "thumbnail" is KEPT — scrubbing it
                    // was why cards/quick sheet showed an MP4 icon
                    // instead of the real thumbnail. It is a public
                    // image URL, not a media credential.
                    for key in [
                        "manifest_url",
                        "http_headers",
                        "requested_downloads",
                        "requested_formats",
                        "requested_subtitles",
                        "webpage_url",
                        "original_url",
                    ] {
                        map.remove(key);
                    }
                    if !map.contains_key("thumbnail") {
                        if let Some(best) = map
                            .get("thumbnails")
                            .and_then(Value::as_array)
                            .and_then(|a| a.last())
                            .and_then(|e| e.get("url"))
                            .cloned()
                        {
                            map.insert("thumbnail".into(), best);
                        }
                    }
                    if !keep_url {
                        map.remove("url");
                    }
                    for (key, v) in map.iter_mut() {
                        if key == "entries" {
                            if let Value::Array(items) = v {
                                for item in items {
                                    scrub(item, true);
                                }
                                continue;
                            }
                        }
                        if key == "thumbnails" {
                            *v = Value::Array(Vec::new());
                            continue;
                        }
                        scrub(v, false);
                    }
                }
                Value::Array(items) => {
                    for item in items {
                        scrub(item, keep_url);
                    }
                }
                _ => {}
            }
        }
        scrub(value, false);
    }

    fn snapshot_json(snap: &dm_media::JobSnapshot) -> Value {
        serde_json::to_value(snap).unwrap_or_else(|_| json!({"id": snap.id, "state": snap.state}))
    }

    /// Rewrite a lone video-only format id into `video+audio` using
    /// the cached probe, so no caller can accidentally download a
    /// silent video. Selectors that already merge, fall back, or
    /// filter (`+`, `/`, `[`) pass through; so do combined/audio
    /// ids and ids the cache does not know.
    fn guard_silent_selector(mgr: &MediaManager, url: &str, selector: String) -> String {
        if selector.contains(['+', '/', '[', '(', ',']) {
            return selector;
        }
        let Some(info) = mgr.cached_probe_info(url) else {
            return selector;
        };
        let Some(format) = info
            .formats
            .iter()
            .find(|f| f.format_id.as_deref() == Some(selector.as_str()))
        else {
            return selector;
        };
        if !format.has_video() || format.has_audio() {
            return selector;
        }
        let best_audio = info
            .formats
            .iter()
            .filter(|f| f.has_audio() && !f.has_video())
            .max_by_key(|f| f.abr.or(f.tbr).map(|v| v.round() as u64).unwrap_or(0));
        match best_audio.and_then(|a| a.format_id.as_deref()) {
            Some(audio_id) => format!("{selector}+{audio_id}"),
            None => selector,
        }
    }

    /// Tries to start an Accelerated job (docs/06 section 1) from a
    /// cached probe: explicit format ids (`format_ids`) or a preset
    /// whose best plain-HTTPS pick(s) are unambiguous. Returns None
    /// to use Delegate (HLS/DASH, audio-extraction presets, probe
    /// cache miss, no plain formats).
    fn try_start_accelerated(
        p: &Value,
        url: &str,
        selector: &str,
        defaults: &MediaDefaults,
    ) -> Option<Result<String, DmError>> {
        // Accelerated downloads bypass yt-dlp, so they cannot honour
        // --limit-rate; a configured/per-request limit forces Delegate.
        let limit = p
            .get("speed_limit_bps")
            .and_then(Value::as_u64)
            .unwrap_or(defaults.speed_limit_bps);
        if limit > 0 {
            return None;
        }
        let mgr = media_manager();
        let binary = mgr.components.resolve_binary(ComponentKind::YtDlp)?;
        let opts = ProbeOptions {
            cookies: cookies_from(p, defaults),
            fallback_browser: opt_str(p, "browser_cookies"),
            proxy: proxy_from(p, defaults),
            js_runtime: resolve_js_runtime(),
            flat_playlist: false,
            ..ProbeOptions::default()
        };
        let info = mgr.probe(&binary, url, &opts).ok()?;
        // Choice comes from the same real quality options the UI
        // shows (or the explicit format ids the UI picked). A lone
        // video-only stream is NEVER accelerated on its own — that
        // was a silent-video route: pair it with the best audio
        // format, or fall back to Delegate which merges via yt-dlp.
        let plain_by_id = |id: &str| {
            info.formats
                .iter()
                .find(|f| f.format_id.as_deref() == Some(id))
                .filter(|f| dm_media::is_plain_https_format(f))
                .cloned()
        };
        let best_plain_audio = || {
            info.formats
                .iter()
                .filter(|f| f.has_audio() && !f.has_video())
                .filter(|f| dm_media::is_plain_https_format(f))
                .max_by_key(|f| f.size_bytes().unwrap_or(0))
                .cloned()
        };
        let mut chosen: Vec<dm_media::Format> =
            if let Some(ids) = p.get("format_ids").and_then(Value::as_array) {
                let ids: Vec<&str> = ids.iter().filter_map(Value::as_str).collect();
                if ids.is_empty() {
                    Vec::new()
                } else {
                    ids.iter().filter_map(|id| plain_by_id(id)).collect()
                }
            } else {
                let preset = opt_str(p, "preset").unwrap_or_else(|| "best".to_string());
                let options = quality_options(&info, true);
                let option = options
                    .iter()
                    .find(|o| o.preset == Some(preset.as_str()))
                    .or_else(|| {
                        // Saved cap above everything available (or
                        // between groups): highest group at/under
                        // the cap, else Best — never a fake quality.
                        let cap = match preset.as_str() {
                            "1080p" => Some(1080),
                            "720p" => Some(720),
                            _ => None,
                        };
                        cap.and_then(|cap| {
                            options.iter().find(|o| {
                                !o.audio_only && o.quality_height.is_some_and(|h| h <= cap)
                            })
                        })
                        .or_else(|| options.iter().find(|o| !o.audio_only))
                    });
                match option {
                    Some(o) if !o.format_ids.is_empty() => o
                        .format_ids
                        .iter()
                        .filter_map(|id| plain_by_id(id))
                        .collect(),
                    _ => Vec::new(),
                }
            };
        // Explicit ids that are not all plain-HTTPS (DASH/HLS):
        // Delegate handles them; do not silently drop a leg.
        if let Some(ids) = p.get("format_ids").and_then(Value::as_array) {
            if !ids.is_empty() && chosen.len() != ids.len() {
                return None;
            }
        }
        let has_video = chosen.iter().any(|f| f.has_video());
        let has_audio = chosen.iter().any(|f| f.has_audio());
        if has_video && !has_audio {
            match best_plain_audio() {
                Some(audio) => chosen.push(audio),
                // No plain audio leg: Delegate merges (or the
                // source truly has no audio — yt-dlp decides).
                None => return None,
            }
        }
        if chosen.is_empty() {
            return None;
        }
        let spec = build_spec(p, url, selector, defaults);
        if spec.audio_format.is_some() && chosen.len() == 1 {
            return None;
        }
        Some(
            mgr.start_accelerated(&binary, spec, chosen, info.title.clone(), info.id.clone())
                .map_err(map_err),
        )
    }

    static MEDIA_IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    struct MediaGuard;
    impl Drop for MediaGuard {
        fn drop(&mut self) {
            MEDIA_IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    fn media_guard() -> Result<MediaGuard, DmError> {
        // A16: yt-dlp probes/downloads are process-spawning; bound them.
        if MEDIA_IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 4 {
            MEDIA_IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            return Err(DmError::retryable(
                "busy",
                "too many concurrent media requests",
                "retry in a few seconds",
            ));
        }
        Ok(MediaGuard)
    }

    fn check_channel(p: &Value) -> Result<String, DmError> {
        match opt_str(p, "channel").as_deref() {
            None | Some("stable") => Ok("stable".into()),
            Some("nightly") => Ok("nightly".into()),
            _ => Err(err("invalid", "channel must be stable or nightly")),
        }
    }

    /// Handle one media/components command.
    pub fn dispatch_media(
        cmd: &str,
        p: &Value,
        defaults: &MediaDefaults,
    ) -> Result<Value, DmError> {
        let mgr = media_manager();
        // A07 (desktop surface): validate the dangerous string fields
        // even for desktop callers. Extension callers never reach
        // these fields (server authorize() preset-only allowlist).
        if matches!(cmd, "media_probe" | "media_download") {
            if let Some(browser) = opt_str(p, "browser") {
                if !matches!(
                    browser.as_str(),
                    "chrome"
                        | "chromium"
                        | "firefox"
                        | "brave"
                        | "edge"
                        | "opera"
                        | "vivaldi"
                        | "safari"
                        | "whale"
                ) {
                    return Err(err("invalid", "unknown browser for cookie extraction"));
                }
            }
            if let Some(selector) = opt_str(p, "format_selector") {
                if selector.len() > 512 || selector.chars().any(|c| c.is_control()) {
                    return Err(err("invalid", "format_selector is invalid"));
                }
            }
            if let Some(langs) = p.get("subtitle_langs").and_then(Value::as_array) {
                if langs.len() > 32
                    || langs.iter().any(|l| {
                        l.as_str().is_none_or(|s| {
                            s.len() > 35
                                || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        })
                    })
                {
                    return Err(err("invalid", "subtitle_langs is invalid"));
                }
            }
            if let Some(url) = opt_str(p, "url") {
                let lower = url.to_ascii_lowercase();
                if url.len() > 16_384
                    || !(lower.starts_with("http://") || lower.starts_with("https://"))
                {
                    return Err(err("unsupported_scheme", "media url must be http/https"));
                }
            }
            if let Some(v) = p.get("speed_limit_bps") {
                if !v.is_null() && v.as_u64().is_none_or(|n| n > 1_000_000_000_000) {
                    return Err(err(
                        "invalid",
                        "speed_limit_bps must be an integer in 0..=1000000000000",
                    ));
                }
            }
            if let Some(v) = p.get("private") {
                if !v.is_null() && !v.is_boolean() {
                    return Err(err("invalid", "private must be a boolean"));
                }
            }
        }
        match cmd {
            "media_supported" => {
                let url = req_str(p, "url")?;
                // Classification first: file-host pages, direct
                // file URLs and unknown links are direct/grabber
                // downloads, never a media quality picker. Only a
                // supported media site (Play allowlist in play-safe
                // builds, full yt-dlp site list otherwise) answers
                // supported. A live generic-extractor probe must
                // not upgrade an unknown page to "media" — it
                // succeeds on almost any page with an og:video tag.
                let kind = classify_link(&url);
                let supported = kind == LinkKind::Media;
                Ok(json!({
                    "supported": supported,
                    "kind": kind.as_str(),
                    "url": url,
                    "source": "list",
                }))
            }
            "media_probe" => {
                let _guard = media_guard()?;
                let url = req_str(p, "url")?;
                let preset = opt_str(p, "preset");
                let open_picker = p
                    .get("open_picker")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let binary = resolve_ytdlp()?;
                let opts = ProbeOptions {
                    cookies: cookies_from(p, defaults),
                    fallback_browser: opt_str(p, "browser_cookies"),
                    proxy: proxy_from(p, defaults),
                    js_runtime: resolve_js_runtime(),
                    flat_playlist: p
                        .get("flat_playlist")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    ..ProbeOptions::default()
                };
                let info = mgr.probe(&binary, &url, &opts).map_err(map_err)?;
                // Signed media URLs must not leak into API JSON/logs:
                // typed Format.url is already skip-serialized; scrub the
                // same keys from the flattened `extra` passthrough.
                let mut probe_value =
                    serde_json::to_value(&info).map_err(|e| err("media_error", e.to_string()))?;
                scrub_signed_urls(&mut probe_value);
                // Honest capability data for the UI (audit §1C):
                // without ffmpeg, presets are combined/as-is and
                // labels must say so; the probe carries
                // best_combined_height + per-format video_only
                // warnings for the exact-format picker.
                // Desktop yt-dlp may still find a system ffmpeg on
                // PATH even when resolve_ffmpeg is None; Android
                // availability is exactly the bundled binary.
                let ffmpeg_available = !cfg!(target_os = "android") || resolve_ffmpeg().is_some();
                // Real qualities only, derived from the probed
                // formats — the UI renders exactly these options
                // (no fake 1080p/720p when the source lacks them),
                // each selector already carrying its audio leg.
                let options = quality_options(&info, ffmpeg_available);
                let options_json = serde_json::to_value(&options).unwrap_or_else(|_| json!([]));
                if let Some(obj) = probe_value.as_object_mut() {
                    obj.insert("quality_options".into(), options_json.clone());
                }
                let mut resp = json!({
                    "probe": probe_value,
                    "quality_options": options_json,
                    "preset": preset,
                    "open_picker": open_picker || preset.as_deref() == Some("more") || preset.is_none(),
                    "ffmpeg_available": ffmpeg_available,
                    "preset_labels": preset_labels(ffmpeg_available),
                    "player_client": info.probe_player_client,
                });
                // A concrete pill preset is a download choice: probe for
                // metadata, then start the job immediately (Delegate
                // by default, Accelerated when mode requests it).
                if let Some(selector) = preset.as_deref().and_then(preset_selector) {
                    let accelerated = cfg!(target_os = "ios")
                        || opt_str(p, "mode").as_deref() == Some("accelerated");
                    let started = if accelerated {
                        match try_start_accelerated(p, &url, selector, defaults) {
                            Some(res) => res,
                            None => {
                                let spec = build_spec(p, &url, selector, defaults);
                                mgr.start_download(&binary, spec).map_err(map_err)
                            }
                        }
                    } else {
                        let spec = build_spec(p, &url, selector, defaults);
                        mgr.start_download(&binary, spec).map_err(map_err)
                    };
                    match started {
                        Ok(job_id) => {
                            resp["job_id"] = json!(job_id);
                            resp["started"] = json!(true);
                        }
                        Err(mapped) => {
                            // Probe succeeded; report the start failure
                            // without discarding the probe result.
                            resp["start_error"] = json!({
                                "code": mapped.code,
                                "message": mapped.message,
                            });
                        }
                    }
                }
                Ok(resp)
            }
            "media_download" => {
                let _guard = media_guard()?;
                let url = req_str(p, "url")?;
                let selector = opt_str(p, "format_selector")
                    .or_else(|| {
                        opt_str(p, "preset")
                            .as_deref()
                            .and_then(preset_selector)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "bv+ba/b".to_string());
                // Guard: a lone video-only format id (exact-format
                // pickers, older clients) must merge with the best
                // audio format instead of downloading silent video.
                // Uses the cached probe only — re-probing here
                // would queue behind the global yt-dlp lock.
                let selector = guard_silent_selector(mgr, &url, selector);
                let binary = resolve_ytdlp()?;
                let accelerated =
                    cfg!(target_os = "ios") || opt_str(p, "mode").as_deref() == Some("accelerated");
                let job_id = if accelerated {
                    match try_start_accelerated(p, &url, &selector, defaults) {
                        Some(res) => res?,
                        None => {
                            let spec = build_spec(p, &url, &selector, defaults);
                            mgr.start_download(&binary, spec).map_err(map_err)?
                        }
                    }
                } else {
                    let spec = build_spec(p, &url, &selector, defaults);
                    mgr.start_download(&binary, spec).map_err(map_err)?
                };
                let snap = mgr.snapshot(&job_id).map_err(map_err)?;
                Ok(json!({"job_id": job_id, "snapshot": snapshot_json(&snap)}))
            }
            "media_pause" => {
                let id = req_str(p, "id")?;
                let snap = mgr.pause(&id).map_err(map_err)?;
                Ok(snapshot_json(&snap))
            }
            "media_resume" => {
                let id = req_str(p, "id")?;
                let binary = resolve_ytdlp()?;
                let snap = mgr.resume(&id, &binary).map_err(map_err)?;
                Ok(snapshot_json(&snap))
            }
            "media_cancel" => {
                let id = req_str(p, "id")?;
                let snap = mgr.cancel(&id).map_err(map_err)?;
                Ok(snapshot_json(&snap))
            }
            "media_job" => {
                let id = req_str(p, "id")?;
                let snap = mgr.snapshot(&id).map_err(map_err)?;
                Ok(snapshot_json(&snap))
            }
            "media_jobs" => {
                let items: Vec<Value> = mgr.snapshots().iter().map(snapshot_json).collect();
                Ok(json!({"items": items}))
            }
            "media_remove" => {
                let id = req_str(p, "id")?;
                Ok(json!({"removed": mgr.remove(&id)}))
            }
            "media_rename_final" => {
                let id = req_str(p, "id")?;
                let path = req_str(p, "path")?;
                Ok(json!({"renamed": mgr.rename_final(&id, PathBuf::from(path))}))
            }
            "components_list" => {
                let items = mgr.components.list_all_checked().map_err(map_err)?;
                Ok(json!({"items": serde_json::to_value(&items).unwrap_or(Value::Null)}))
            }
            "components_registry_staging_status" => {
                let present = mgr.components.registry_staging_present().map_err(map_err)?;
                let path = mgr.components.root().join("components.json.tmp");
                Ok(json!({"present": present, "path": path.to_string_lossy()}))
            }
            "components_staging_paths" => {
                let (paths, incomplete) = mgr
                    .components
                    .observe_component_staging_paths()
                    .map_err(map_err)?;
                let paths: Vec<String> = paths
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect();
                Ok(json!({"paths": paths, "incomplete": incomplete}))
            }
            "components_unregistered_paths" => {
                let (paths, incomplete) = mgr
                    .components
                    .observe_unregistered_component_paths()
                    .map_err(map_err)?;
                let paths: Vec<String> = paths
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect();
                Ok(json!({"paths": paths, "incomplete": incomplete}))
            }
            "components_install" => {
                let name = req_str(p, "name")?;
                let kind = ComponentKind::from_name(&name)
                    .ok_or_else(|| err("invalid", format!("unknown component: {name}")))?;
                let channel = check_channel(p)?;
                let installed = mgr.components.install(kind, &channel).map_err(map_err)?;
                Ok(serde_json::to_value(&installed).unwrap_or_else(|_| json!({"name": name})))
            }
            "components_check" => {
                let force = p.get("force").and_then(Value::as_bool).unwrap_or(false);
                let channel = check_channel(p)?;
                let kinds: Vec<ComponentKind> = match opt_str(p, "name") {
                    Some(name) => vec![ComponentKind::from_name(&name)
                        .ok_or_else(|| err("invalid", format!("unknown component: {name}")))?],
                    None => ComponentKind::all().to_vec(),
                };
                let mut items = Vec::new();
                for kind in kinds {
                    let status = match mgr.components.check_updates(kind, &channel, force) {
                        Ok(status) => status,
                        // ffmpeg has no remote update channel outside
                        // Windows in v1: skip it instead of failing the
                        // whole check on every platform.
                        Err(MediaError::InvalidSpec(_))
                            if kind == ComponentKind::Ffmpeg && !cfg!(windows) =>
                        {
                            continue;
                        }
                        Err(e) => return Err(map_err(e)),
                    };
                    items.push(serde_json::to_value(&status).unwrap_or(Value::Null));
                }
                Ok(json!({"items": items}))
            }
            "components_rollback" => {
                let name = req_str(p, "name")?;
                let kind = ComponentKind::from_name(&name)
                    .ok_or_else(|| err("invalid", format!("unknown component: {name}")))?;
                let version = mgr.components.rollback(kind).map_err(map_err)?;
                Ok(json!({"name": name, "version": version}))
            }
            other => Err(err(
                "unknown_command",
                format!("unknown media command: {other}"),
            )),
        }
    }

    #[cfg(test)]
    mod defaults_tests {
        use super::*;

        fn defaults() -> MediaDefaults {
            MediaDefaults {
                proxy: Some("socks5://127.0.0.1:1080".into()),
                cookies_file: Some(PathBuf::from("/data/login-cookies/cookies.txt")),
                speed_limit_bps: 0,
                private_mode: false,
            }
        }

        #[test]
        fn defaults_apply_and_explicit_fields_win() {
            let d = defaults();
            let empty = json!({});
            assert_eq!(
                proxy_from(&empty, &d).as_deref(),
                Some("socks5://127.0.0.1:1080")
            );
            assert_eq!(
                cookies_from(&empty, &d),
                CookiesMode::File(PathBuf::from("/data/login-cookies/cookies.txt"))
            );
            let spec = build_spec(&empty, "https://example.com/v", "best", &d);
            assert_eq!(spec.proxy.as_deref(), Some("socks5://127.0.0.1:1080"));
            assert_eq!(
                spec.cookies.args(),
                vec![
                    "--cookies".to_string(),
                    "/data/login-cookies/cookies.txt".to_string()
                ]
            );
            let explicit =
                json!({"proxy": "http://127.0.0.1:8080", "cookies_file": "/tmp/other.txt"});
            assert_eq!(
                proxy_from(&explicit, &d).as_deref(),
                Some("http://127.0.0.1:8080")
            );
            assert_eq!(
                cookies_from(&explicit, &d),
                CookiesMode::File(PathBuf::from("/tmp/other.txt"))
            );
            let none = MediaDefaults::default();
            assert_eq!(proxy_from(&empty, &none), None);
            assert_eq!(cookies_from(&empty, &none), CookiesMode::None);
        }
    }
}

/// Handle one `media_*` / `components_*` command.
pub fn dispatch_media(cmd: &str, p: &Value, defaults: &MediaDefaults) -> Result<Value, DmError> {
    #[cfg(feature = "media-ytdlp")]
    {
        inner::dispatch_media(cmd, p, defaults)
    }
    #[cfg(not(feature = "media-ytdlp"))]
    {
        let _ = (cmd, p, defaults);
        Err(DmError::new(
            "media_disabled",
            "media support is not built into this build",
        ))
    }
}

/// Seed bundled package media tools into the managed components
/// registry (docs/06 §2). Called once from app startup with the
/// package's resource directory; returns how many tools were seeded.
/// No-op without the media-ytdlp feature.
pub fn seed_bundled_media(resource_dir: &std::path::Path) -> usize {
    #[cfg(feature = "media-ytdlp")]
    {
        // Tauri preserves the configured relative path, so a bundled
        // `resources/media-tools` lands under `<resource_dir>/resources/`;
        // other layouts place it directly under `<resource_dir>/`. Try
        // both, and log what we actually see when neither has a manifest
        // (offline installs previously failed silently here).
        let candidates = [
            resource_dir.join("media-tools"),
            resource_dir.join("resources").join("media-tools"),
        ];
        for dir in candidates {
            if dir.join("manifest.json").exists() {
                let n = inner::seed_bundled_tools_default(&dir);
                if n > 0 {
                    eprintln!("getrix: seeded {n} bundled tool(s) from {}", dir.display());
                }
                return n;
            }
        }
        // No staged manifest is the expected default: the tools are
        // downloaded in the background on first run, not bundled.
        let _ = resource_dir;
        0
    }
    #[cfg(not(feature = "media-ytdlp"))]
    {
        let _ = resource_dir;
        0
    }
}

/// Bootstrap missing media components over the network (docs/06 §2):
/// downloads the latest checksum-verified release for each component
/// that has neither a managed copy nor a system binary. Meant for a
/// background startup thread; returns how many were installed.
/// No-op without the media-ytdlp feature.
pub fn ensure_media_components() -> usize {
    #[cfg(feature = "media-ytdlp")]
    {
        inner::ensure_missing_components()
    }
    #[cfg(not(feature = "media-ytdlp"))]
    {
        0
    }
}

/// True when the background media bootstrap has nothing left to
/// install. The retry thread polls this to decide its sleep interval.
/// No-op (true) without the media-ytdlp feature.
pub fn media_components_ready() -> bool {
    #[cfg(feature = "media-ytdlp")]
    {
        inner::media_components_ready()
    }
    #[cfg(not(feature = "media-ytdlp"))]
    {
        true
    }
}

/// Whether background component auto-update is enabled
/// (`components_auto_update` setting, default on). Manual
/// install/check commands ignore this; it only gates the
/// unattended background updater.
pub fn components_auto_update_enabled(manager: &crate::manager::DownloadManager) -> bool {
    let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
    store
        .get_setting("components_auto_update")
        .ok()
        .flatten()
        .as_deref()
        != Some("0")
}

/// Background refresh of managed media components (yt-dlp, deno,
/// ffmpeg): check the publishers (throttled to once per 12 h per
/// component) and install the latest release where it differs. Only
/// components already installed as managed versions are touched.
/// Returns the names updated in this pass. No-op without the
/// media-ytdlp feature.
pub fn auto_update_media_components() -> Vec<String> {
    #[cfg(feature = "media-ytdlp")]
    {
        inner::media_manager().components.auto_update_all()
    }
    #[cfg(not(feature = "media-ytdlp"))]
    {
        Vec::new()
    }
}
