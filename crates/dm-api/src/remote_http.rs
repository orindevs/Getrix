//! Strict, bounded HTTP/1.1 request parsing for an unintegrated remote UI.
//! No socket is opened here. A future TLS listener must apply deadlines,
//! admission/concurrency limits, host validation, and secure response headers.
use std::{
    collections::HashMap,
    io::{self, Read},
    time::{Duration, Instant},
};

const MAX_HEADER_BYTES: usize = 8192;
const MAX_HEADERS: usize = 32;

// Deliberately no Debug implementation: authorization is sensitive.
#[derive(PartialEq, Eq)]
pub struct RemoteRequest {
    pub method: String,
    pub path: String,
    pub host: String,
    pub origin: Option<String>,
    pub authorization: Option<String>,
}

fn bad_request() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid remote request")
}
/// Parse one bodyless HTTP/1.1 request. The connection must not be reused and
/// the reader must be protected by a timeout; pipelining is unsupported.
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
    if header_end > MAX_HEADER_BYTES || bytes.len() > header_end {
        // Oversize header, or a body/pipelined bytes on a bodyless route.
        return Err(bad_request());
    }
    bytes.truncate(header_end);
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
    if headers.contains_key("transfer-encoding")
        || headers
            .get("content-length")
            .is_some_and(|value| value != "0")
    {
        return Err(bad_request());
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
    })
}
