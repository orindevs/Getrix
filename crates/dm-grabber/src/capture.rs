//! Experimental raw capture archive. It is not an offline website and does
//! not execute or rewrite HTML. A failed write can leave a partial archive.
//! No untrusted URL is ever used as a filesystem path.
use crate::site_crawl::CrawledPage;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use url::Url;

const MAGIC: &[u8] = b"GETRIX-CAPTURE\0\x01";
const MAX_PAGES: usize = 256;
const MAX_TOTAL: u64 = 8 * 1024 * 1024;
const MAX_PAGE: usize = 256 * 1024;
const MAX_URL: usize = 8192;
const MAX_TYPE: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("capture exceeds limits")]
    Limits,
    #[error("capture I/O failed")]
    Io(#[from] io::Error),
    #[error("capture archive is invalid")]
    Invalid,
}

fn validate(pages: &[CrawledPage]) -> Result<(), CaptureError> {
    if pages.len() > MAX_PAGES {
        return Err(CaptureError::Limits);
    }
    let mut total = 0u64;
    for page in pages {
        // Same URL policy as read_capture (C30): write must never
        // produce an archive read then rejects.
        if !matches!(page.url.scheme(), "http" | "https")
            || page.url.host().is_none()
            || !page.url.username().is_empty()
            || page.url.password().is_some()
        {
            return Err(CaptureError::Invalid);
        }
        if page.url.as_str().len() > MAX_URL
            || page.content_type.as_deref().unwrap_or("").len() > MAX_TYPE
            || page.body.len() > MAX_PAGE
        {
            return Err(CaptureError::Limits);
        }
        total = total
            .checked_add(page.body.len() as u64)
            .ok_or(CaptureError::Limits)?;
        if total > MAX_TOTAL {
            return Err(CaptureError::Limits);
        }
    }
    Ok(())
}

/// Length-framed raw records: magic/version, u32 count, then for each record
/// u32 URL length, u32 content-type length, u64 body length and the bytes.
/// URLs and response bodies may contain private data. This output is untrusted
/// and must not be rendered as active content or automatically extracted.
pub fn write_capture(pages: &[CrawledPage], output: &mut impl Write) -> Result<(), CaptureError> {
    validate(pages)?;
    output.write_all(MAGIC)?;
    output.write_all(&(pages.len() as u32).to_be_bytes())?;
    for page in pages {
        let url = page.url.as_str().as_bytes();
        let content_type = page.content_type.as_deref().unwrap_or("").as_bytes();
        output.write_all(&(url.len() as u32).to_be_bytes())?;
        output.write_all(&(content_type.len() as u32).to_be_bytes())?;
        output.write_all(&(page.body.len() as u64).to_be_bytes())?;
        output.write_all(url)?;
        output.write_all(content_type)?;
        output.write_all(&page.body)?;
    }
    output.flush()?;
    Ok(())
}

/// Decode one bounded archive without interpreting its contents as paths or
/// rendering HTML. Rejects malformed lengths, unsupported URLs and trailing
/// bytes. A blocking reader must have its own timeout; use a regular file.
pub fn read_capture(input: &mut impl Read) -> Result<Vec<CrawledPage>, CaptureError> {
    let mut magic = vec![0; MAGIC.len()];
    input.read_exact(&mut magic)?;
    if magic != MAGIC {
        return Err(CaptureError::Invalid);
    }
    fn u32_value(reader: &mut impl Read) -> Result<u32, CaptureError> {
        let mut bytes = [0; 4];
        reader.read_exact(&mut bytes)?;
        Ok(u32::from_be_bytes(bytes))
    }
    fn u64_value(reader: &mut impl Read) -> Result<u64, CaptureError> {
        let mut bytes = [0; 8];
        reader.read_exact(&mut bytes)?;
        Ok(u64::from_be_bytes(bytes))
    }
    let count = u32_value(input)? as usize;
    if count > MAX_PAGES {
        return Err(CaptureError::Limits);
    }
    let mut pages = Vec::with_capacity(count);
    let mut total = 0u64;
    for _ in 0..count {
        let url_len = u32_value(input)? as usize;
        let type_len = u32_value(input)? as usize;
        let body_len = u64_value(input)?;
        total = total.checked_add(body_len).ok_or(CaptureError::Limits)?;
        if url_len > MAX_URL
            || type_len > MAX_TYPE
            || body_len > MAX_PAGE as u64
            || total > MAX_TOTAL
        {
            return Err(CaptureError::Limits);
        }
        let mut url = vec![0; url_len];
        input.read_exact(&mut url)?;
        let mut kind = vec![0; type_len];
        input.read_exact(&mut kind)?;
        let mut body = vec![0; body_len as usize];
        input.read_exact(&mut body)?;
        let raw = std::str::from_utf8(&url).map_err(|_| CaptureError::Invalid)?;
        let parsed = Url::parse(raw).map_err(|_| CaptureError::Invalid)?;
        if !matches!(parsed.scheme(), "http" | "https")
            || parsed.host().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(CaptureError::Invalid);
        }
        let kind = String::from_utf8(kind).map_err(|_| CaptureError::Invalid)?;
        pages.push(CrawledPage {
            url: parsed,
            content_type: if kind.is_empty() { None } else { Some(kind) },
            body,
        });
    }
    let mut extra = [0; 1];
    if input.read(&mut extra)? != 0 {
        return Err(CaptureError::Invalid);
    }
    Ok(pages)
}

/// Create exactly the user-selected file, refusing an existing file or link.
/// Symlink or reparse-point ancestors are rejected, but same-user directory
/// moves are not confined. Windows is unverified. On error a partial file may remain.
/// No caller should expose this as a finished site grabber until verified.
pub fn create_capture(path: &Path, pages: &[CrawledPage]) -> Result<(), CaptureError> {
    validate(pages)?;
    let mut file = open_new_capture(path)?;
    write_capture(pages, &mut file)?;
    file.sync_all()?;
    Ok(())
}

/// Open a new user-chosen capture file without replacing an existing entry.
pub(crate) fn open_new_capture(path: &Path) -> Result<File, CaptureError> {
    Ok(dm_core::new_output::create_new(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_rejects_unreadable_archive_pages() {
        let page = CrawledPage {
            url: Url::parse("ftp://example.com/file").unwrap(),
            content_type: None,
            body: b"x".to_vec(),
        };
        let mut out = Vec::new();
        assert!(write_capture(&[page], &mut out).is_err());
        assert!(out.is_empty());
    }

    #[test]
    fn round_trip() {
        let page = CrawledPage {
            url: Url::parse("https://example.com/a?b=1").unwrap(),
            content_type: Some("text/html".into()),
            body: b"<html></html>".to_vec(),
        };
        let mut out = Vec::new();
        write_capture(&[page], &mut out).unwrap();
        let pages = read_capture(&mut &out[..]).unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].url.as_str(), "https://example.com/a?b=1");
    }
}
