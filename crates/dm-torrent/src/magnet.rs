//! Strict bounded v1 magnet infohash extraction. Discovery is not implemented.
use crate::TorrentError;
const MAX_MAGNET_LEN: usize = 64 * 1024;
fn bad(s: &str) -> TorrentError {
    TorrentError::Rejected(s.into())
}
fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
fn unescape(s: &str) -> Result<Vec<u8>, TorrentError> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                if i + 2 >= b.len() {
                    return Err(bad("bad percent escape"));
                }
                let h = hex(b[i + 1]).ok_or_else(|| bad("bad percent escape"))?;
                let l = hex(b[i + 2]).ok_or_else(|| bad("bad percent escape"))?;
                out.push(h << 4 | l);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(out)
}
fn hash(s: &[u8]) -> Result<[u8; 20], TorrentError> {
    let mut result = [0; 20];
    match s.len() {
        40 => {
            for (i, chunk) in s.as_chunks::<2>().0.iter().enumerate() {
                result[i] = (hex(chunk[0]).ok_or_else(|| bad("invalid hex infohash"))? << 4)
                    | hex(chunk[1]).ok_or_else(|| bad("invalid hex infohash"))?;
            }
        }
        32 => {
            let mut bits = 0u32;
            let mut count = 0usize;
            let mut n = 0usize;
            for &b in s {
                let v = match b.to_ascii_uppercase() {
                    b'A'..=b'Z' => b.to_ascii_uppercase() - b'A',
                    b'2'..=b'7' => b - b'2' + 26,
                    _ => return Err(bad("invalid base32 infohash")),
                };
                bits = (bits << 5) | u32::from(v);
                count += 5;
                if count >= 8 {
                    count -= 8;
                    result[n] = (bits >> count) as u8;
                    n += 1;
                    bits &= (1 << count) - 1;
                }
            }
        }
        _ => return Err(bad("invalid infohash length")),
    }
    Ok(result)
}
/// Decode the original v1 `btih` topic without trusting engine metadata parsers.
pub fn v1_infohash(uri: &str) -> Result<[u8; 20], TorrentError> {
    if uri.len() > MAX_MAGNET_LEN {
        return Err(bad("magnet exceeds length limit"));
    }
    // Strip any fragment; it is not part of the query (C26).
    let uri = uri.split('#').next().unwrap_or(uri);
    let query = uri
        .strip_prefix("magnet:?")
        .ok_or_else(|| bad("invalid magnet scheme"))?;
    let mut found = None;
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        // Only `xt` matters here: a bad percent escape in an
        // unrelated parameter (e.g. `dn=100%zz`) must not reject the
        // whole magnet (C26). Names are compared after lenient
        // decoding so percent-encoded names behave consistently.
        let Ok(name) = unescape(name) else {
            continue;
        };
        if name != b"xt" {
            continue;
        }
        let value = unescape(value)?;
        if value.len() >= 9 && value[..9].eq_ignore_ascii_case(b"urn:btih:") {
            let current = hash(&value[9..])?;
            if found.is_some_and(|v| v != current) {
                return Err(bad("conflicting magnet topics"));
            }
            found = Some(current);
        }
    }
    found.ok_or_else(|| bad("missing v1 btih"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn bad_escape_in_unrelated_param_and_fragment_ok() {
        let uri = format!("magnet:?xt=urn:btih:{HASH}&dn=100%zz#frag");
        assert!(v1_infohash(&uri).is_ok());
        let uri = format!("magnet:?dn=%zz&xt=urn:btih:{HASH}");
        assert!(v1_infohash(&uri).is_ok());
    }

    #[test]
    fn conflicting_topics_still_rejected() {
        let uri = format!(
            "magnet:?xt=urn:btih:{HASH}&xt=urn:btih:ffffffffffffffffffffffffffffffffffffffff"
        );
        assert!(v1_infohash(&uri).is_err());
    }
}
