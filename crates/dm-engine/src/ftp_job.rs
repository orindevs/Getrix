//! Experimental anonymous plaintext FTP file job. Not connected to the app or
//! queue manager. The caller supplies a resolved server address and owns DNS
//! and destination trust decisions; FTPS and durable resumption are absent.
use crate::ftp_source::{parse_ftp_source, FtpSourceError};
use crate::ftp_transfer::{retrieve, FtpTransferError};
use std::io::{self, Read, Seek, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum FtpJobError {
    #[error(transparent)]
    Source(#[from] FtpSourceError),
    #[error(transparent)]
    Transfer(#[from] FtpTransferError),
    #[error("FTP destination or connection failed")]
    Io(#[from] io::Error),
    #[error("resolved FTP server port does not match the URL")]
    AddressMismatch,
    #[error("invalid FTP server IP, destination, or byte limit")]
    InvalidInput,
    #[error("FTP resume prefix failed verification")]
    Resume(#[source] io::Error),
}

fn part_path(destination: &Path) -> PathBuf {
    let mut os = destination.as_os_str().to_owned();
    os.push(".part");
    PathBuf::from(os)
}

/// Publish a completed `.part` to the destination without ever replacing
/// an existing file (atomic hard link, then unlink the partial name).
fn publish_part(part: &Path, destination: &Path) -> Result<(), FtpJobError> {
    std::fs::hard_link(part, destination)?;
    let _ = std::fs::remove_file(part);
    Ok(())
}

/// Desktop adapter: requires a caller-verified explicit IP, per-job consent,
/// absolute destination, and a bounded transfer. This is not a queue job.
pub fn retrieve_desktop(
    url: &str,
    server_ip: &str,
    destination: &Path,
    max_bytes: u64,
    consent: bool,
    cancelled: impl Fn() -> bool,
) -> Result<u64, FtpJobError> {
    let source = parse_ftp_source(url, consent)?;
    let ip: IpAddr = server_ip.parse().map_err(|_| FtpJobError::InvalidInput)?;
    if !destination.is_absolute()
        || destination.file_name().is_none()
        || max_bytes == 0
        || max_bytes > 16 * 1024 * 1024 * 1024
    {
        return Err(FtpJobError::InvalidInput);
    }
    retrieve_anonymous_to_new_file(
        url,
        consent,
        SocketAddr::new(ip, source.port),
        destination,
        max_bytes,
        Duration::from_secs(30),
        cancelled,
    )
}

/// Experimental desktop resume. The caller must obtain a separate explicit
/// confirmation for modifying an existing file and ensure exclusive access;
/// currently only Unix supports opening an existing partial safely.
pub fn resume_desktop(
    url: &str,
    server_ip: &str,
    destination: &Path,
    max_bytes: u64,
    consent: bool,
    cancelled: impl Fn() -> bool,
) -> Result<u64, FtpJobError> {
    let source = parse_ftp_source(url, consent)?;
    let ip: IpAddr = server_ip.parse().map_err(|_| FtpJobError::InvalidInput)?;
    if !destination.is_absolute()
        || destination.file_name().is_none()
        || max_bytes == 0
        || max_bytes > 16 * 1024 * 1024 * 1024
    {
        return Err(FtpJobError::InvalidInput);
    }
    if cancelled() {
        return Err(FtpJobError::Transfer(FtpTransferError::Cancelled));
    }
    // Resume state lives in `<dest>.part`; the destination name only
    // appears once the transfer is complete and verified (C32). An
    // existing destination with no partial is already published/foreign.
    let part = part_path(destination);
    let mut partial = dm_core::new_output::open_existing_partial(&part)?;
    let prefix = partial.metadata()?.len();
    let count = retrieve_anonymous_into_partial(
        url,
        consent,
        SocketAddr::new(ip, source.port),
        &mut partial,
        prefix,
        max_bytes,
        Duration::from_secs(30),
        &cancelled,
    )?;
    partial.sync_all()?;
    drop(partial);
    publish_part(&part, destination)?;
    Ok(count)
}

/// Retransfer and verify a caller-owned partial prefix before appending.
/// This experimental handle-only API deliberately does not open paths or
/// publish a result. The caller must supply a safely opened exclusive regular
/// file, ensure the `prefix_len` still matches its true length, apply a trusted
/// address policy and sync/publish only after success. FTP is plaintext and has
/// no content authenticity; failures or cancellation may leave appended data.
/// The byte limit covers the entire response, including the rechecked prefix.
#[allow(clippy::too_many_arguments)]
pub fn retrieve_anonymous_into_partial<T: Read + Write + Seek>(
    url: &str,
    plaintext_consent: bool,
    address: SocketAddr,
    partial: &mut T,
    prefix_len: u64,
    max_bytes: u64,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
) -> Result<u64, FtpJobError> {
    let source = parse_ftp_source(url, plaintext_consent)?;
    if source.port != address.port() {
        return Err(FtpJobError::AddressMismatch);
    }
    if max_bytes == 0 || prefix_len > max_bytes || timeout.is_zero() {
        return Err(FtpJobError::InvalidInput);
    }
    if cancelled() {
        return Err(FtpJobError::Transfer(FtpTransferError::Cancelled));
    }
    let mut verified = crate::ftp_resume::PrefixVerifiedWriter::new(partial, prefix_len)
        .map_err(FtpJobError::Resume)?;
    if cancelled() {
        return Err(FtpJobError::Transfer(FtpTransferError::Cancelled));
    }
    let connection = TcpStream::connect_timeout(&address, timeout)?;
    let count = retrieve(
        connection,
        "anonymous",
        "anonymous@",
        &source.path,
        &mut verified,
        max_bytes,
        timeout,
        &cancelled,
    )?;
    verified.finish().map_err(FtpJobError::Resume)?;
    Ok(count)
}

/// Retrieve an explicitly approved plaintext FTP URL to a new caller-selected
/// file. The caller must resolve the hostname to `address` without proxies,
/// validate its own network policy, and use a trusted destination directory.
/// The server and network can observe data; authentication is anonymous only.
/// Existing files are never replaced. Symlink/reparse-point ancestors are
/// rejected but same-user directory moves are not confined; Windows is unverified.
/// On error or cancel only `<dest>.part` remains; the destination is published by hard link on success. Queue integration is absent.
pub fn retrieve_anonymous_to_new_file(
    url: &str,
    plaintext_consent: bool,
    address: SocketAddr,
    destination: &Path,
    max_bytes: u64,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
) -> Result<u64, FtpJobError> {
    let source = parse_ftp_source(url, plaintext_consent)?;
    if source.port != address.port() {
        return Err(FtpJobError::AddressMismatch);
    }
    if max_bytes == 0 || timeout.is_zero() {
        return Err(FtpJobError::Transfer(FtpTransferError::InvalidArgument));
    }
    if cancelled() {
        return Err(FtpJobError::Transfer(FtpTransferError::Cancelled));
    }
    // Transfer into `<dest>.part` and publish only on success, so a
    // partial file never masquerades as a finished download (C32).
    let part = part_path(destination);
    let mut file = dm_core::new_output::create_new(&part)?;
    if cancelled() {
        return Err(FtpJobError::Transfer(FtpTransferError::Cancelled));
    }
    let connection = TcpStream::connect_timeout(&address, timeout)?;
    let count = retrieve(
        connection,
        "anonymous",
        "anonymous@",
        &source.path,
        &mut file,
        max_bytes,
        timeout,
        cancelled,
    )?;
    file.sync_all()?;
    drop(file);
    publish_part(&part, destination)?;
    Ok(count)
}
