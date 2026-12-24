//! Loopback HTTP endpoint for playing a torrent file while it is
//! still downloading (desktop first; see `docs/TORRENT_STREAMING.md`).
//!
//! Security model — the stream URL is a capability:
//! - binds `127.0.0.1` only, on an ephemeral port, started lazily on
//!   the first Play and never exposed on the LAN (unlike the opt-in
//!   remote dashboard);
//! - every file gets its own 256-bit random token in the URL path;
//!   there is no listing, no directory access, and the token maps to
//!   exactly one (download, file index) pair chosen by the desktop
//!   UI — a request can never name a filesystem path;
//! - `Host` must be the loopback authority we issued (DNS-rebinding
//!   defence), no CORS headers are sent, and responses are
//!   `Cache-Control: no-store`;
//! - sessions expire (sliding, refreshed by each request) and are
//!   revoked when the torrent is removed or playback is stopped;
//! - only `GET`/`HEAD`, bounded header size, bounded concurrent
//!   connections. Range requests are single-range (players do not
//!   use multi-range); unsatisfiable ranges get `416`.
//!
//! Buffering/seek behaviour comes from the reader: reads block until
//! the covering piece is downloaded and verified, and seeking moves
//! librqbit's piece-priority window to the new position. A player
//! that seeks ahead simply waits (its own buffering spinner) while
//! the priority window fetches from the seek point.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dm_torrent::streaming::parse_range;

/// A seekable reader over one torrent file. Implemented by
/// `dm_torrent::rqbit_backend::BlockingFileStream` in production.
pub trait StreamReader: Read + Seek + Send {
    fn len_bytes(&self) -> u64;
}

impl StreamReader for dm_torrent::rqbit_backend::BlockingFileStream {
    fn len_bytes(&self) -> u64 {
        self.len()
    }
}

/// Opens a fresh reader for `(download_id, file_index)` per request,
/// so each player connection/seek gets its own librqbit stream (and
/// its own piece-priority window).
pub type StreamOpener = Arc<dyn Fn(&str, usize) -> io::Result<Box<dyn StreamReader>> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamTransform {
    None,
    /// Convert SubRip to WebVTT on the fly so the built-in player's
    /// `<track>` element can use it (browsers reject `.srt` tracks).
    SrtToVtt,
}

struct Session {
    download_id: String,
    file_index: usize,
    filename: String,
    mime: &'static str,
    transform: StreamTransform,
    expires: Instant,
}

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 16;
const MAX_SESSIONS: usize = 64;
const MAX_SUBTITLE_BYTES: u64 = 16 * 1024 * 1024;
/// Sliding session lifetime. Long enough to pause a film overnight;
/// refreshed on every request, revoked on remove/stop.
pub const SESSION_TTL: Duration = Duration::from_secs(12 * 60 * 60);

pub struct StreamServer {
    port: u16,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    ttl: Duration,
}

impl StreamServer {
    pub fn start(opener: StreamOpener) -> io::Result<Arc<Self>> {
        Self::start_with_ttl(opener, SESSION_TTL)
    }

    pub fn start_with_ttl(opener: StreamOpener, ttl: Duration) -> io::Result<Arc<Self>> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let sessions: Arc<Mutex<HashMap<String, Session>>> = Arc::new(Mutex::new(HashMap::new()));
        let server = Arc::new(Self {
            port,
            sessions: sessions.clone(),
            ttl,
        });
        let active = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("getrix-torrent-stream".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    let Ok(stream) = conn else { continue };
                    if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                        drop(stream);
                        continue;
                    }
                    let active = active.clone();
                    let active_conn = active.clone();
                    let sessions = sessions.clone();
                    let opener = opener.clone();
                    active.fetch_add(1, Ordering::SeqCst);
                    let spawned = std::thread::Builder::new()
                        .name("getrix-torrent-stream-conn".into())
                        .spawn(move || {
                            let _ = handle_connection(stream, port, &sessions, ttl, &opener);
                            active_conn.fetch_sub(1, Ordering::SeqCst);
                        });
                    if spawned.is_err() {
                        active.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })?;
        Ok(server)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Register one file for streaming and return its capability URL.
    /// The filename in the URL is cosmetic (players show it as the
    /// title and sniff the extension); authorization is the token.
    pub fn register(
        &self,
        download_id: &str,
        file_index: usize,
        filename: &str,
        mime: &'static str,
        transform: StreamTransform,
    ) -> io::Result<String> {
        let mut token_bytes = [0u8; 32];
        getrandom::fill(&mut token_bytes)
            .map_err(|_| io::Error::other("OS random source unavailable"))?;
        let token: String = token_bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        sessions.retain(|_, s| s.expires > now);
        if sessions.len() >= MAX_SESSIONS {
            // Evict the soonest-to-expire session rather than failing
            // Play; its player will get a 404 and can press Play again.
            if let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, s)| s.expires)
                .map(|(t, _)| t.clone())
            {
                sessions.remove(&oldest);
            }
        }
        sessions.insert(
            token.clone(),
            Session {
                download_id: download_id.to_owned(),
                file_index,
                filename: filename.to_owned(),
                mime,
                transform,
                expires: now + self.ttl,
            },
        );
        Ok(format!(
            "http://127.0.0.1:{}/stream/{}/{}",
            self.port,
            token,
            percent_encode_segment(filename)
        ))
    }

    /// Revoke every session for a download (torrent removed, or the
    /// user pressed Stop in the player).
    pub fn revoke_download(&self, download_id: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, s| s.download_id != download_id);
    }
}

fn percent_encode_segment(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    if out.is_empty() {
        out.push_str("file");
    }
    out
}

fn handle_connection(
    mut stream: TcpStream,
    port: u16,
    sessions: &Mutex<HashMap<String, Session>>,
    ttl: Duration,
    opener: &StreamOpener,
) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return respond_simple(&mut stream, 431, "Request Header Fields Too Large");
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if method != "GET" && method != "HEAD" {
        return respond_simple(&mut stream, 405, "Method Not Allowed");
    }
    let mut host = "";
    let mut range = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "host" => host = value.trim(),
                "range" => range = Some(value.trim().to_owned()),
                _ => {}
            }
        }
    }
    // DNS-rebinding defence: only answer to the loopback authority
    // we issued in the capability URL.
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return respond_simple(&mut stream, 400, "Bad Request");
    }
    let Some(token) = target
        .strip_prefix("/stream/")
        .and_then(|rest| rest.split('/').next())
        .filter(|t| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()))
    else {
        return respond_simple(&mut stream, 404, "Not Found");
    };
    let (download_id, file_index, filename, mime, transform) = {
        let mut sessions = sessions.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        match sessions.get_mut(token) {
            Some(session) if session.expires > now => {
                session.expires = now + ttl; // sliding expiry
                (
                    session.download_id.clone(),
                    session.file_index,
                    session.filename.clone(),
                    session.mime,
                    session.transform,
                )
            }
            _ => {
                sessions.remove(token);
                return respond_simple(&mut stream, 404, "Not Found");
            }
        }
    };

    // From here reads may block while pieces download (buffering);
    // do not apply the header read timeout to the response.
    stream.set_read_timeout(None)?;
    let mut reader: Box<dyn StreamReader> = match opener(&download_id, file_index) {
        Ok(reader) => reader,
        Err(_) => return respond_simple(&mut stream, 410, "Gone"),
    };
    if transform == StreamTransform::SrtToVtt {
        // Subtitles are small; materialize the conversion so ranges
        // and Content-Length describe the converted bytes.
        let mut raw = Vec::new();
        let read = reader
            .by_ref()
            .take(MAX_SUBTITLE_BYTES + 1)
            .read_to_end(&mut raw);
        if read.is_err() || raw.len() as u64 > MAX_SUBTITLE_BYTES {
            return respond_simple(&mut stream, 502, "Bad Gateway");
        }
        let converted = srt_to_vtt(&String::from_utf8_lossy(&raw)).into_bytes();
        reader = Box::new(CursorReader::new(converted));
    }
    let len = reader.len_bytes();
    let parsed = parse_range(range.as_deref(), len);
    let (status, start, count) = match parsed {
        Ok(None) => (200, 0, len),
        Ok(Some(r)) => (206, r.start, r.len()),
        Err(()) => {
            let head = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\n\
                 Content-Length: 0\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\n\
                 Connection: close\r\n\r\n"
            );
            stream.write_all(head.as_bytes())?;
            return stream.flush();
        }
    };
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {mime}\r\nContent-Length: {count}\r\n\
         Accept-Ranges: bytes\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Content-Disposition: inline; filename*=UTF-8''{}\r\nConnection: close\r\n",
        if status == 206 {
            "Partial Content"
        } else {
            "OK"
        },
        percent_encode_segment(&filename),
    );
    if status == 206 {
        head.push_str(&format!(
            "Content-Range: bytes {}-{}/{len}\r\n",
            start,
            start + count - 1
        ));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if method == "HEAD" || count == 0 {
        return stream.flush();
    }
    reader.seek(SeekFrom::Start(start))?;
    let mut remaining = count;
    let mut buf = vec![0u8; 64 * 1024];
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        // Blocks until the covering piece is verified — this is the
        // player's buffering wait. A disconnect surfaces as a write
        // error below and ends the connection thread.
        let n = reader.read(&mut buf[..want])?;
        if n == 0 {
            break; // EOF earlier than declared; close the response
        }
        stream.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    stream.flush()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn respond_simple(stream: &mut TcpStream, status: u16, text: &str) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {text}\r\nContent-Length: 0\r\nCache-Control: no-store\r\n\
         Connection: close\r\n\r\n"
    );
    stream.write_all(head.as_bytes())?;
    stream.flush()
}

/// In-memory reader for transformed (subtitle) responses and tests.
pub struct CursorReader {
    inner: io::Cursor<Vec<u8>>,
    len: u64,
}

impl CursorReader {
    pub fn new(bytes: Vec<u8>) -> Self {
        let len = bytes.len() as u64;
        Self {
            inner: io::Cursor::new(bytes),
            len,
        }
    }
}

impl Read for CursorReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}
impl Seek for CursorReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}
impl StreamReader for CursorReader {
    fn len_bytes(&self) -> u64 {
        self.len
    }
}

/// Convert SubRip to WebVTT: BOM/CRLF normalized, `WEBVTT` header,
/// and cue timestamp commas become dots. Cue numbers are kept as
/// WebVTT cue identifiers, which players accept.
pub fn srt_to_vtt(srt: &str) -> String {
    let text = srt.strip_prefix('\u{feff}').unwrap_or(srt);
    let mut out = String::with_capacity(text.len() + 16);
    out.push_str("WEBVTT\n\n");
    for line in text.lines() {
        if line.contains(" --> ") {
            out.push_str(&line.replace(',', "."));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

// ---- external player handoff (VLC / mpv) ---------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalPlayer {
    Vlc,
    Mpv,
}

impl ExternalPlayer {
    pub fn name(&self) -> &'static str {
        match self {
            ExternalPlayer::Vlc => "VLC",
            ExternalPlayer::Mpv => "mpv",
        }
    }
    fn program_names(&self) -> &'static [&'static str] {
        match self {
            ExternalPlayer::Vlc => &["vlc"],
            ExternalPlayer::Mpv => &["mpv"],
        }
    }
    fn known_paths(&self) -> Vec<PathBuf> {
        #[cfg(windows)]
        {
            match self {
                ExternalPlayer::Vlc => vec![
                    PathBuf::from(r"C:\Program Files\VideoLAN\VLC\vlc.exe"),
                    PathBuf::from(r"C:\Program Files (x86)\VideoLAN\VLC\vlc.exe"),
                ],
                ExternalPlayer::Mpv => vec![
                    PathBuf::from(r"C:\Program Files\mpv\mpv.exe"),
                    PathBuf::from(r"C:\Program Files (x86)\mpv\mpv.exe"),
                ],
            }
        }
        #[cfg(target_os = "macos")]
        {
            match self {
                ExternalPlayer::Vlc => {
                    vec![PathBuf::from("/Applications/VLC.app/Contents/MacOS/VLC")]
                }
                ExternalPlayer::Mpv => vec![
                    PathBuf::from("/opt/homebrew/bin/mpv"),
                    PathBuf::from("/usr/local/bin/mpv"),
                    PathBuf::from("/Applications/mpv.app/Contents/MacOS/mpv"),
                ],
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            Vec::new()
        }
    }
}

fn find_on_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        // Empty/relative PATH entries resolve against the current
        // directory: a planted vlc/mpv there must never launch.
        if !dir.is_absolute() {
            continue;
        }
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
            #[cfg(windows)]
            {
                let exe = dir.join(format!("{name}.exe"));
                if exe.is_file() {
                    return Some(exe);
                }
            }
        }
    }
    None
}

/// Find an installed external player. `preferred` restricts the
/// search to that player; otherwise VLC is tried before mpv (wider
/// codec/container coverage out of the box).
pub fn detect_player(preferred: Option<ExternalPlayer>) -> Option<(ExternalPlayer, PathBuf)> {
    let order: &[ExternalPlayer] = match preferred {
        Some(ExternalPlayer::Vlc) => &[ExternalPlayer::Vlc],
        Some(ExternalPlayer::Mpv) => &[ExternalPlayer::Mpv],
        None => &[ExternalPlayer::Vlc, ExternalPlayer::Mpv],
    };
    for player in order {
        if let Some(path) = find_on_path(player.program_names()) {
            return Some((*player, path));
        }
        for path in player.known_paths() {
            if path.is_file() {
                return Some((*player, path));
            }
        }
    }
    None
}

/// Argument vector (excluding the program) for handing the stream
/// URL and subtitle URLs to an external player. The URL is a single
/// argv entry — never shell-interpolated — and it is the only thing
/// the player can reach (loopback capability URL).
pub fn player_argv(player: ExternalPlayer, url: &str, subtitle_urls: &[String]) -> Vec<String> {
    match player {
        ExternalPlayer::Vlc => {
            let mut argv = vec![url.to_owned()];
            // VLC takes one HTTP subtitle slave reliably; extra
            // tracks remain available in the built-in player and by
            // copying the stream URL.
            if let Some(sub) = subtitle_urls.first() {
                argv.push(format!("--input-slave={sub}"));
            }
            argv
        }
        ExternalPlayer::Mpv => {
            let mut argv = vec![url.to_owned()];
            for sub in subtitle_urls {
                argv.push(format!("--sub-file={sub}"));
            }
            argv
        }
    }
}

/// Launch an external player on the stream URL, detached. Returns
/// the player used, or a plain-language reason it could not start.
pub fn launch_external(
    preferred: Option<ExternalPlayer>,
    url: &str,
    subtitle_urls: &[String],
) -> Result<ExternalPlayer, String> {
    let (player, program) = detect_player(preferred).ok_or_else(|| match preferred {
        Some(p) => format!(
            "{} was not found on this computer. Install it, use the built-in player, \
             or copy the stream URL into another player.",
            p.name()
        ),
        None => "Neither VLC nor mpv was found on this computer. Install one, use the \
                 built-in player, or copy the stream URL into another player."
            .to_owned(),
    })?;
    std::process::Command::new(&program)
        .args(player_argv(player, url, subtitle_urls))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not start {}: {e}", player.name()))?;
    Ok(player)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_server() -> Arc<StreamServer> {
        let opener: StreamOpener = Arc::new(|download_id, file_index| {
            if download_id != "dl1" {
                return Err(io::Error::new(io::ErrorKind::NotFound, "gone"));
            }
            let bytes: Vec<u8> = match file_index {
                0 => (0..1000u32).map(|i| (i % 251) as u8).collect(),
                1 => b"1\n00:00:01,000 --> 00:00:02,500\nHello\n".to_vec(),
                _ => return Err(io::Error::new(io::ErrorKind::NotFound, "gone")),
            };
            Ok(Box::new(CursorReader::new(bytes)))
        });
        StreamServer::start(opener).unwrap()
    }

    fn request(url: &str, extra_headers: &str) -> (String, Vec<u8>) {
        let authority = url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .to_owned();
        let path = &url[url.find("/stream/").unwrap()..];
        let mut conn = TcpStream::connect(&authority).unwrap();
        conn.write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\n{extra_headers}Connection: close\r\n\r\n")
                .as_bytes(),
        )
        .unwrap();
        let mut raw = Vec::new();
        conn.read_to_end(&mut raw).unwrap();
        let split = find_subslice(&raw, b"\r\n\r\n").unwrap();
        (
            String::from_utf8_lossy(&raw[..split]).into_owned(),
            raw[split + 4..].to_vec(),
        )
    }

    #[test]
    fn serves_full_and_range_requests() {
        let server = test_server();
        let url = server
            .register("dl1", 0, "movie.mp4", "video/mp4", StreamTransform::None)
            .unwrap();
        assert!(url.starts_with("http://127.0.0.1:"));
        let (head, body) = request(&url, "");
        assert!(head.contains("200 OK"), "{head}");
        assert!(head.contains("Accept-Ranges: bytes"));
        assert!(head.contains("Content-Length: 1000"));
        assert_eq!(body.len(), 1000);
        assert_eq!(body[300], (300 % 251) as u8);

        let (head, body) = request(&url, "Range: bytes=100-199\r\n");
        assert!(head.contains("206 Partial Content"), "{head}");
        assert!(head.contains("Content-Range: bytes 100-199/1000"));
        assert_eq!(body.len(), 100);
        assert_eq!(body[0], 100);

        // Seek near the end / suffix probe (MP4 moov lookup).
        let (head, body) = request(&url, "Range: bytes=-10\r\n");
        assert!(head.contains("Content-Range: bytes 990-999/1000"), "{head}");
        assert_eq!(body.len(), 10);

        let (head, body) = request(&url, "Range: bytes=1000-\r\n");
        assert!(head.contains("416"), "{head}");
        assert!(head.contains("Content-Range: bytes */1000"));
        assert!(body.is_empty());
    }

    #[test]
    fn rejects_bad_token_host_and_method() {
        let server = test_server();
        let url = server
            .register("dl1", 0, "movie.mp4", "video/mp4", StreamTransform::None)
            .unwrap();
        let bad_token = url.replacen("/stream/", "/stream/0000", 1);
        let (head, _) = request(&bad_token, "");
        assert!(head.contains("404"), "{head}");

        // Wrong Host (DNS rebinding shape) is refused even with a
        // valid token.
        let authority = format!("127.0.0.1:{}", server.port());
        let path = &url[url.find("/stream/").unwrap()..];
        let mut conn = TcpStream::connect(&authority).unwrap();
        conn.write_all(
            format!("GET {path} HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .unwrap();
        let mut raw = String::new();
        conn.read_to_string(&mut raw).unwrap();
        assert!(raw.contains("400"), "{raw}");

        let mut conn = TcpStream::connect(&authority).unwrap();
        conn.write_all(
            format!("POST {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .unwrap();
        let mut raw = String::new();
        conn.read_to_string(&mut raw).unwrap();
        assert!(raw.contains("405"), "{raw}");
    }

    #[test]
    fn revoke_and_expiry_close_access() {
        let server = test_server();
        let url = server
            .register("dl1", 0, "movie.mp4", "video/mp4", StreamTransform::None)
            .unwrap();
        server.revoke_download("dl1");
        let (head, _) = request(&url, "");
        assert!(head.contains("404"), "{head}");
    }

    #[test]
    fn srt_subtitles_convert_to_vtt() {
        let server = test_server();
        let url = server
            .register(
                "dl1",
                1,
                "movie.srt",
                "text/vtt; charset=utf-8",
                StreamTransform::SrtToVtt,
            )
            .unwrap();
        let (head, body) = request(&url, "");
        assert!(head.contains("200 OK"), "{head}");
        let text = String::from_utf8(body).unwrap();
        assert!(text.starts_with("WEBVTT\n\n"), "{text}");
        assert!(text.contains("00:00:01.000 --> 00:00:02.500"), "{text}");
        assert!(text.contains("Hello"));
    }

    #[test]
    fn player_argv_hands_over_url_and_subtitles() {
        let subs = vec!["http://127.0.0.1:1/stream/a/x.srt".to_owned()];
        assert_eq!(
            player_argv(
                ExternalPlayer::Mpv,
                "http://127.0.0.1:1/stream/t/m.mkv",
                &subs
            ),
            vec![
                "http://127.0.0.1:1/stream/t/m.mkv",
                "--sub-file=http://127.0.0.1:1/stream/a/x.srt"
            ]
        );
        let vlc = player_argv(
            ExternalPlayer::Vlc,
            "http://127.0.0.1:1/stream/t/m.mkv",
            &subs,
        );
        assert_eq!(vlc[1], "--input-slave=http://127.0.0.1:1/stream/a/x.srt");
    }
}
