//! Conservative FTP URL parsing for the experimental retrieval primitive.
//! This does not enable FTP in the application or store credentials.
use reqwest::Url;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FtpSourceError {
    #[error("FTP URL is invalid or unsupported")]
    Invalid,
    #[error("FTP transmits data and credentials without encryption; explicit consent is required")]
    PlaintextConsentRequired,
}

/// Address and decoded path only: embedded usernames and passwords are rejected
/// so they cannot accidentally enter queue records, diagnostics or logs.
#[derive(Debug, PartialEq, Eq)]
pub struct FtpSource {
    pub host: String,
    pub port: u16,
    pub path: String,
}

fn decode_path(path: &str) -> Result<String, FtpSourceError> {
    let input = path.as_bytes();
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' {
            if i + 2 >= input.len() {
                return Err(FtpSourceError::Invalid);
            }
            let hex = |b: u8| (b as char).to_digit(16).map(|n| n as u8);
            let byte = hex(input[i + 1])
                .zip(hex(input[i + 2]))
                .map(|(a, b)| a * 16 + b)
                .ok_or(FtpSourceError::Invalid)?;
            out.push(byte);
            i += 3;
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    let value = String::from_utf8(out).map_err(|_| FtpSourceError::Invalid)?;
    if value.len() > 2048
        || value == "/"
        || value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
    {
        return Err(FtpSourceError::Invalid);
    }
    Ok(value)
}

/// Parse only plaintext FTP with explicit per-operation consent. FTPS, URL
/// credentials, queries, fragments and transfer-type suffixes are unsupported.
pub fn parse_ftp_source(input: &str, allow_plaintext: bool) -> Result<FtpSource, FtpSourceError> {
    if !allow_plaintext {
        return Err(FtpSourceError::PlaintextConsentRequired);
    }
    if input.len() > 8192 {
        return Err(FtpSourceError::Invalid);
    }
    let url = Url::parse(input).map_err(|_| FtpSourceError::Invalid)?;
    if url.scheme() != "ftp"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path().contains(';')
    {
        return Err(FtpSourceError::Invalid);
    }
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or(FtpSourceError::Invalid)?
        .to_owned();
    let port = url
        .port_or_known_default()
        .filter(|&p| p != 0)
        .ok_or(FtpSourceError::Invalid)?;
    Ok(FtpSource {
        host,
        port,
        path: decode_path(url.path())?,
    })
}
