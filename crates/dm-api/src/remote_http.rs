//! Strict, bounded HTTP/1.1 request parsing for the LAN remote UI.
//! No socket is opened here; the listener applies deadlines,
//! admission/concurrency limits, host validation, and secure response
//! headers. GET requests are bodyless; POST requests may carry one
//! bounded JSON body (remote-control actions).
use std::{
    collections::HashMap,
    io::{self, Read},
    time::{Duration, Instant},
};

const MAX_HEADER_BYTES: usize = 8192;
const MAX_HEADERS: usize = 32;
/// Largest accepted request body. Remote actions are tiny JSON objects
/// (a URL is capped at 16 KiB by `remote_control`); anything bigger is
/// rejected before it is buffered.
pub const MAX_BODY_BYTES: usize = 32 * 1024;

// Deliberately no Debug implementation: authorization is sensitive.
#[derive(PartialEq, Eq)]
pub struct RemoteRequest {
    pub method: String,
    pub path: String,
    pub host: String,
    pub origin: Option<String>,
    pub authorization: Option<String>,
    pub content_type: Option<String>,
    /// Raw request body (empty for GET). JSON parsing/validation is
    /// the caller's job (`remote_control::parse_action`).
    pub body: Vec<u8>,
}

fn bad_request() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid remote request")
}
/// Parse one HTTP/1.1 request with an optional bounded body. The
/// connection must not be reused and the reader must be protected by a
/// timeout; pipelining is unsupported.
pub fn read_request(reader: &mut impl Read) -> io::Result<RemoteRequest> {
    // Buffered reads with a total deadline (A15): no 1-byte drip.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut bytes = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if bytes.len() >= MAX_HEADER_BYTES || Instant::now() >= deadline {
            return Err(bad_request());
        }
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            return Err(bad_request());
        }
        bytes.extend_from_slice(&chunk[..n]);
    };
    if header_end > MAX_HEADER_BYTES {
        return Err(bad_request());
    }
    // Bytes already read past the header terminator are the start of
    // the body (validated against Content-Length below).
    let mut body: Vec<u8> = bytes.split_off(header_end);
    let text = std::str::from_utf8(&bytes).map_err(|_| bad_request())?;
    let mut lines = text[..text.len() - 4].split("\r\n");
    let first = lines.next().ok_or_else(bad_request)?;
    let mut words = first.split(' ');
    let method = words.next().ok_or_else(bad_request)?;
    let path = words.next().ok_or_else(bad_request)?;
    if words.next() != Some("HTTP/1.1")
        || words.next().is_some()
        || !matches!(method, "GET" | "POST")
        || path.len() > 256
        || !path.starts_with('/')
        || path.starts_with("//")
        || !path.is_ascii()
        || path.bytes().any(|b| b <= b' ' || b == 0x7f || b == b'#')
    {
        return Err(bad_request());
    }
    let mut headers = HashMap::new();
    for line in lines {
        if headers.len() >= MAX_HEADERS || line.is_empty() || line.starts_with([' ', '\t']) {
            return Err(bad_request());
        }
        let (name, value) = line.split_once(':').ok_or_else(bad_request)?;
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(bad_request());
        }
        let value = value.trim_matches([' ', '\t']);
        if !value.is_ascii() || value.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(bad_request());
        }
        if headers
            .insert(name.to_ascii_lowercase(), value.to_owned())
            .is_some()
        {
            return Err(bad_request());
        }
    }
    if headers.contains_key("transfer-encoding") {
        // Chunked bodies are never needed here and are a classic
        // smuggling vector; Content-Length framing only.
        return Err(bad_request());
    }
    let content_length: usize = match headers.get("content-length") {
        None => 0,
        Some(value) => {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad_request());
            }
            value.parse().map_err(|_| bad_request())?
        }
    };
    if content_length > MAX_BODY_BYTES || (method == "GET" && content_length != 0) {
        return Err(bad_request());
    }
    if body.len() > content_length {
        // Pipelined bytes beyond the declared body.
        return Err(bad_request());
    }
    let mut chunk = [0u8; 4096];
    while body.len() < content_length {
        if Instant::now() >= deadline {
            return Err(bad_request());
        }
        let want = (content_length - body.len()).min(chunk.len());
        let n = reader.read(&mut chunk[..want])?;
        if n == 0 {
            return Err(bad_request());
        }
        body.extend_from_slice(&chunk[..n]);
    }
    let host = headers
        .remove("host")
        .filter(|s| !s.is_empty())
        .ok_or_else(bad_request)?;
    Ok(RemoteRequest {
        method: method.into(),
        path: path.into(),
        host,
        origin: headers.remove("origin"),
        authorization: headers.remove("authorization"),
        content_type: headers.remove("content-type"),
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn parse(raw: &[u8]) -> io::Result<RemoteRequest> {
        read_request(&mut Cursor::new(raw.to_vec()))
    }

    #[test]
    fn get_without_body() {
        let req = parse(b"GET /api/summary HTTP/1.1\r\nHost: 192.168.1.2:51319\r\n\r\n").unwrap();
        assert_eq!(req.method, "GET");
        assert!(req.body.is_empty());
    }

    #[test]
    fn post_with_json_body_split_across_reads() {
        let body = br#"{"url":"https://example.com/f.zip"}"#;
        let mut raw = format!(
            "POST /api/downloads HTTP/1.1\r\nHost: h\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(body);
        let req = parse(&raw).unwrap();
        assert_eq!(req.body, body);
        assert_eq!(req.content_type.as_deref(), Some("application/json"));
    }

    #[test]
    fn rejects_oversize_chunked_pipelined_and_get_bodies() {
        let big = format!(
            "POST /api/downloads HTTP/1.1\r\nHost: h\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        assert!(parse(big.as_bytes()).is_err());
        assert!(parse(
            b"POST /api/downloads HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
        )
        .is_err());
        assert!(parse(
            b"POST /api/downloads HTTP/1.1\r\nHost: h\r\nContent-Length: 2\r\n\r\n{}GET / HTTP/1.1\r\n"
        )
        .is_err());
        assert!(parse(b"GET / HTTP/1.1\r\nHost: h\r\nContent-Length: 2\r\n\r\n{}").is_err());
        // Declared body that never fully arrives.
        assert!(
            parse(b"POST /api/downloads HTTP/1.1\r\nHost: h\r\nContent-Length: 10\r\n\r\n{}")
                .is_err()
        );
        // Duplicate headers stay rejected.
        assert!(parse(b"GET / HTTP/1.1\r\nHost: h\r\nHost: h\r\n\r\n").is_err());
    }
}
