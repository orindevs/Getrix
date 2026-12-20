//! Experimental FTP retrieval into a caller-owned writer. This is deliberately
//! not wired to queued downloads: plaintext credentials, publication, durable
//! resume, progress accounting and desktop integration remain unresolved.
use crate::ftp::{epsv_port, pasv_port, read_reply, FtpReplyError};
use std::io::{self, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;
use std::time::Instant;

#[derive(Debug, thiserror::Error)]
pub enum FtpTransferError {
    #[error("FTP I/O failed")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Reply(#[from] FtpReplyError),
    #[error("FTP server rejected a command (status {0})")]
    Rejected(u16),
    #[error("FTP command argument is invalid")]
    InvalidArgument,
    #[error("FTP transfer was cancelled")]
    Cancelled,
    #[error("FTP transfer exceeded its byte limit")]
    TooLarge,
    #[error("FTP transfer size does not match the server-reported size")]
    SizeMismatch,
    #[error("FTP transfer exceeded its overall deadline")]
    Timeout,
}

fn valid_arg(arg: &str) -> bool {
    !arg.is_empty() && arg.len() <= 2048 && !arg.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}
fn command(
    reader: &mut BufReader<TcpStream>,
    verb: &str,
    arg: Option<&str>,
) -> Result<u16, FtpTransferError> {
    Ok(command_reply(reader, verb, arg)?.code)
}
fn command_reply(
    reader: &mut BufReader<TcpStream>,
    verb: &str,
    arg: Option<&str>,
) -> Result<crate::ftp::Reply, FtpTransferError> {
    if arg.is_some_and(|value| !valid_arg(value)) {
        return Err(FtpTransferError::InvalidArgument);
    }
    let stream = reader.get_mut();
    stream.write_all(verb.as_bytes())?;
    if let Some(value) = arg {
        stream.write_all(b" ")?;
        stream.write_all(value.as_bytes())?;
    }
    stream.write_all(b"\r\n")?;
    stream.flush()?;
    Ok(read_reply(reader)?)
}
fn expect(code: u16, allowed: &[u16]) -> Result<(), FtpTransferError> {
    if allowed.contains(&code) {
        Ok(())
    } else {
        Err(FtpTransferError::Rejected(code))
    }
}

/// Retrieve a file over an already-connected *plaintext* FTP control socket.
/// Callers must explicitly opt in to plaintext, select trustworthy credentials
/// and provide a disposable writer: on errors it may contain partial data and
/// must not be published. The data connection uses the control peer's IP.
/// Resume, proxies, implicit/explicit FTPS and manager integration are absent.
#[allow(clippy::too_many_arguments)]
pub fn retrieve(
    control: TcpStream,
    username: &str,
    password: &str,
    path: &str,
    output: &mut impl Write,
    max_bytes: u64,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
) -> Result<u64, FtpTransferError> {
    if !valid_arg(username)
        || !valid_arg(password)
        || !valid_arg(path)
        || max_bytes == 0
        || timeout.is_zero()
    {
        return Err(FtpTransferError::InvalidArgument);
    }
    let peer = control.peer_addr()?;
    control.set_read_timeout(Some(timeout))?;
    control.set_write_timeout(Some(timeout))?;
    let mut reader = BufReader::new(control);
    let check_cancel = || {
        if cancelled() {
            Err(FtpTransferError::Cancelled)
        } else {
            Ok(())
        }
    };
    check_cancel()?;
    expect(read_reply(&mut reader)?.code, &[220])?;
    check_cancel()?;
    match command(&mut reader, "USER", Some(username))? {
        230 => (),
        331 => {
            check_cancel()?;
            expect(command(&mut reader, "PASS", Some(password))?, &[230])?;
        }
        code => return Err(FtpTransferError::Rejected(code)),
    }
    check_cancel()?;
    expect(command(&mut reader, "TYPE", Some("I"))?, &[200])?;
    check_cancel()?;
    // SIZE (when offered) lets us reject oversize/short transfers (C32).
    let expected_size = match command_reply(&mut reader, "SIZE", Some(path)) {
        Ok(reply) if reply.code == 213 => reply
            .lines
            .last()
            .and_then(|line| std::str::from_utf8(line).ok())
            .and_then(|line| line[4..].trim().parse::<u64>().ok()),
        _ => None,
    };
    if expected_size.is_some_and(|size| size > max_bytes) {
        return Err(FtpTransferError::TooLarge);
    }
    check_cancel()?;
    reader.get_mut().write_all(b"EPSV\r\n")?;
    let epsv_reply = read_reply(&mut reader)?;
    let port = match epsv_port(&epsv_reply) {
        Ok(port) => port,
        Err(_) => {
            // EPSV refused/unparseable: fall back to PASV (C33), still
            // connecting only to the control peer's IP.
            check_cancel()?;
            reader.get_mut().write_all(b"PASV\r\n")?;
            pasv_port(&read_reply(&mut reader)?)?
        }
    };
    check_cancel()?;
    let data_address = SocketAddr::new(peer.ip(), port);
    let mut data = TcpStream::connect_timeout(&data_address, timeout)?;
    data.set_read_timeout(Some(timeout))?;
    check_cancel()?;
    expect(command(&mut reader, "RETR", Some(path))?, &[125, 150])?;
    let mut received = 0u64;
    let mut buffer = [0u8; 8192];
    // Overall deadline (C33): per-read timeouts alone allow an infinite
    // slowloris. Cap total transfer time at max(10x read timeout, 60s)
    // scaled by size is unknowable, so use a generous multiple; cancel
    // is polled between short read slices.
    let deadline = Instant::now() + timeout.saturating_mul(100).max(Duration::from_secs(600));
    data.set_read_timeout(Some(timeout.min(Duration::from_millis(500))))?;
    let mut idle_slices = 0u32;
    loop {
        if cancelled() {
            return Err(FtpTransferError::Cancelled);
        }
        if Instant::now() > deadline {
            return Err(FtpTransferError::Timeout);
        }
        let n = match data.read(&mut buffer) {
            Ok(n) => {
                idle_slices = 0;
                n
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                idle_slices += 1;
                if Duration::from_millis(500) * idle_slices >= timeout {
                    return Err(FtpTransferError::Io(e));
                }
                continue;
            }
            Err(e) => return Err(FtpTransferError::Io(e)),
        };
        if n == 0 {
            break;
        }
        let next = received
            .checked_add(n as u64)
            .ok_or(FtpTransferError::TooLarge)?;
        if next > max_bytes {
            return Err(FtpTransferError::TooLarge);
        }
        output.write_all(&buffer[..n])?;
        received = next;
    }
    drop(data);
    if expected_size.is_some_and(|size| size != received) {
        return Err(FtpTransferError::SizeMismatch);
    }
    check_cancel()?;
    expect(read_reply(&mut reader)?.code, &[226, 250])?;
    check_cancel()?;
    Ok(received)
}
