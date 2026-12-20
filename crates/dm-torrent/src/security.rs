//! Bounded hostile-bencode parsing and portable path checks.
//! Lexical checks alone do not provide filesystem confinement.
use crate::TorrentError;

pub const MAX_METAINFO_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_DEPTH: usize = 64;
pub const MAX_ELEMENTS: usize = 200_000;
fn bad(s: &str) -> TorrentError {
    TorrentError::Rejected(s.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value<'a> {
    Integer(i64),
    Bytes(&'a [u8]),
    List(Vec<Value<'a>>),
    Dict(Vec<(&'a [u8], Value<'a>)>),
}
struct Parser<'a> {
    data: &'a [u8],
    pos: usize,
    elements: usize,
    top_info: Option<(usize, usize)>,
}
impl<'a> Parser<'a> {
    fn count(&mut self) -> Result<(), TorrentError> {
        self.elements += 1;
        if self.elements > MAX_ELEMENTS {
            return Err(bad("bencode element limit exceeded"));
        }
        Ok(())
    }
    fn bytes(&mut self) -> Result<&'a [u8], TorrentError> {
        let start = self.pos;
        while self.data.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        if self.pos == start || self.data.get(self.pos) != Some(&b':') {
            return Err(bad("invalid byte string length"));
        }
        let digits = &self.data[start..self.pos];
        if digits.len() > 1 && digits[0] == b'0' {
            return Err(bad("noncanonical byte string length"));
        }
        let mut n = 0usize;
        for b in digits {
            n = n
                .checked_mul(10)
                .and_then(|n| n.checked_add((b - b'0') as usize))
                .ok_or_else(|| bad("byte string length overflow"))?;
        }
        self.pos += 1;
        let end = self
            .pos
            .checked_add(n)
            .filter(|n| *n <= self.data.len())
            .ok_or_else(|| bad("truncated byte string"))?;
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }
    fn value(&mut self, depth: usize) -> Result<Value<'a>, TorrentError> {
        if depth > MAX_DEPTH {
            return Err(bad("bencode depth limit exceeded"));
        }
        self.count()?;
        match self.data.get(self.pos).copied() {
            Some(b'0'..=b'9') => Ok(Value::Bytes(self.bytes()?)),
            Some(b'i') => {
                self.pos += 1;
                let start = self.pos;
                while self.data.get(self.pos).is_some_and(|v| *v != b'e') {
                    self.pos += 1;
                }
                if self.pos == self.data.len() {
                    return Err(bad("truncated integer"));
                }
                let raw = &self.data[start..self.pos];
                self.pos += 1;
                if raw.is_empty()
                    || raw[0] == b'+'
                    || raw == b"-0"
                    || (raw[0] == b'0' && raw.len() > 1)
                    || (raw[0] == b'-' && (raw.len() == 1 || raw.get(1) == Some(&b'0')))
                {
                    return Err(bad("noncanonical integer"));
                }
                let n = std::str::from_utf8(raw)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                    .ok_or_else(|| bad("invalid integer"))?;
                Ok(Value::Integer(n))
            }
            Some(b'l') => {
                self.pos += 1;
                let mut v = Vec::new();
                while self.data.get(self.pos) != Some(&b'e') {
                    if self.pos >= self.data.len() {
                        return Err(bad("truncated list"));
                    }
                    v.push(self.value(depth + 1)?);
                }
                self.pos += 1;
                Ok(Value::List(v))
            }
            Some(b'd') => {
                self.pos += 1;
                let mut v = Vec::new();
                let mut last: Option<&[u8]> = None;
                while self.data.get(self.pos) != Some(&b'e') {
                    if self.pos >= self.data.len() {
                        return Err(bad("truncated dictionary"));
                    }
                    self.count()?;
                    let key = self.bytes()?;
                    if last.is_some_and(|prev| prev >= key) {
                        return Err(bad("dictionary keys duplicate or unsorted"));
                    }
                    last = Some(key);
                    let start = self.pos;
                    let value = self.value(depth + 1)?;
                    if depth == 0 && key == b"info" {
                        self.top_info = Some((start, self.pos));
                    }
                    v.push((key, value));
                }
                self.pos += 1;
                Ok(Value::Dict(v))
            }
            _ => Err(bad("invalid bencode token")),
        }
    }
}
type ParsedDetails<'a> = (Value<'a>, usize, Option<(usize, usize)>);
fn parse_details(data: &[u8]) -> Result<ParsedDetails<'_>, TorrentError> {
    if data.len() > MAX_METAINFO_BYTES {
        return Err(bad("metadata exceeds 10 MiB"));
    }
    let mut p = Parser {
        data,
        pos: 0,
        elements: 0,
        top_info: None,
    };
    let value = p.value(0)?;
    Ok((value, p.pos, p.top_info))
}
pub(crate) fn parse_prefix(data: &[u8]) -> Result<(Value<'_>, usize), TorrentError> {
    let (value, pos, _) = parse_details(data)?;
    Ok((value, pos))
}
/// Parses the complete envelope and preserves the original top-level info
/// bytes, not a re-encoding or a nested field with the same name.
pub(crate) fn parse_bencode_with_info(data: &[u8]) -> Result<(Value<'_>, &[u8]), TorrentError> {
    let (value, pos, info) = parse_details(data)?;
    if pos != data.len() {
        return Err(bad("trailing bencode data"));
    }
    let (start, end) = info.ok_or_else(|| bad("missing top-level info"))?;
    Ok((value, &data[start..end]))
}
pub fn parse_bencode(data: &[u8]) -> Result<Value<'_>, TorrentError> {
    let (value, consumed) = parse_prefix(data)?;
    if consumed != data.len() {
        return Err(bad("trailing bencode data"));
    }
    Ok(value)
}
/// Portable single path component, not a path and not a security boundary.
pub fn validate_component(name: &str) -> Result<(), TorrentError> {
    if name.is_empty()
        // Enforce a conservative portable component limit *before* cloning
        // a root name into every file path. Without this, a large name and
        // many file records can amplify a bounded metadata blob into gigabytes.
        || name.len() > 255
        || name == "."
        || name == ".."
        || name.ends_with([' ', '.'])
        || name.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
    {
        return Err(bad("unsafe path component"));
    }
    // Windows 8.3 short-name aliases (`LONGFI~1.TXT`) can collide
    // with a long name on NTFS (C23); reject the shape everywhere.
    {
        let bytes = name.as_bytes();
        let tilde_digit = bytes
            .windows(2)
            .any(|w| w[0] == b'~' && w[1].is_ascii_digit());
        let stem_len = name.split('.').next().unwrap_or("").len();
        if tilde_digit && stem_len <= 8 {
            return Err(bad("short-name-shaped path component"));
        }
    }
    // Windows device parsing can ignore ASCII spaces before the first dot.
    // Reject these names conservatively even on hosts where they are ordinary
    // files; this lexical check still does not establish confinement.
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    // Windows also interprets the ISO-8859-1 superscript digits as device
    // numbers (COM¹, LPT², etc.). Ordinary ASCII-only checks miss those.
    let device_digit = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) || matches!(
        device_digit,
        Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    ) {
        return Err(bad("reserved path component"));
    }
    Ok(())
}

/// Fold a path component for alias detection (C23): full Unicode
/// lowercasing, combining-mark stripping, and decomposition of
/// common precomposed Latin letters, so NFC/NFD twins and case
/// variants (Kelvin sign, Turkish dotted capital I) collide.
/// This is a conservative collision detector, not full UTS#39
/// confusable handling.
pub fn fold_component(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        for lower in ch.to_lowercase() {
            // Strip combining marks (NFD accents, dotted-i dot).
            if ('\u{300}'..='\u{36f}').contains(&lower) {
                continue;
            }
            match decompose_latin(lower) {
                Some(base) => out.push_str(base),
                None => out.push(lower),
            }
        }
    }
    out
}

/// Base-letter decomposition for common precomposed Latin letters.
fn decompose_latin(ch: char) -> Option<&'static str> {
    Some(match ch {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ȁ' | 'ȃ' | 'ạ' | 'ả' | 'ấ'
        | 'ầ' | 'ẩ' | 'ẫ' | 'ậ' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' => "a",
        'æ' | 'ǽ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ȅ' | 'ȇ' | 'ẹ' | 'ẻ' | 'ẽ' | 'ế'
        | 'ề' | 'ể' | 'ễ' | 'ệ' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ị' | 'ỉ' => "i",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' | 'ȍ' | 'ȏ' | 'ọ' | 'ỏ' | 'ố'
        | 'ồ' | 'ổ' | 'ỗ' | 'ộ' | 'ớ' | 'ờ' | 'ở' | 'ỡ' | 'ợ' => "o",
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ǔ' | 'ȕ' | 'ȗ' | 'ụ' | 'ủ'
        | 'ứ' | 'ừ' | 'ử' | 'ữ' | 'ự' => "u",
        'ý' | 'ÿ' | 'ŷ' | 'ỳ' | 'ỵ' | 'ỷ' | 'ỹ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        'þ' => "th",
        'ﬁ' => "fi",
        'ﬂ' => "fl",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_collides_aliases() {
        assert_eq!(
            fold_component("café.txt"),
            fold_component("cafe\u{301}.txt")
        );
        assert_eq!(fold_component("\u{212a}elvin"), fold_component("kelvin"));
        assert_eq!(fold_component("İSTANBUL"), fold_component("istanbul"));
        assert_ne!(fold_component("a.txt"), fold_component("b.txt"));
    }

    #[test]
    fn short_name_components_rejected() {
        assert!(validate_component("LONGFI~1.TXT").is_err());
        assert!(validate_component("longfilename.txt").is_ok());
        assert!(validate_component("my~file.txt").is_ok());
    }
}
