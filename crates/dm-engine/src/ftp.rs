//! FTP protocol primitives. Not connected to the download engine yet.
//! In particular these functions do not provide authentication, TLS, resume,
//! destination publication, or an FTP client. Do not accept FTP downloads on
//! their strength alone.
use std::io::{self, BufRead, Read};

const MAX_LINE: usize = 4096;
const MAX_REPLY: usize = 32768;
const MAX_LINES: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum FtpReplyError {
    #[error("FTP response I/O failed")]
    Io(#[from] io::Error),
    #[error("FTP response is malformed or exceeds limits")]
    Invalid,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    pub code: u16,
    /// Complete CRLF-terminated lines, including the status prefix.
    pub lines: Vec<Vec<u8>>,
}

/// Read one FTP response, including an RFC 959 multiline response. The
/// reader retains any subsequent response. Callers must impose socket timeouts.
pub fn read_reply(reader: &mut impl BufRead) -> Result<Reply, FtpReplyError> {
    let mut lines = Vec::new();
    let mut total = 0usize;
    let mut expected = None;
    for _ in 0..MAX_LINES {
        let mut line = Vec::new();
        (&mut *reader)
            .take((MAX_LINE + 1) as u64)
            .read_until(b'\n', &mut line)?;
        total = total
            .checked_add(line.len())
            .ok_or(FtpReplyError::Invalid)?;
        if line.len() > MAX_LINE || total > MAX_REPLY || !line.ends_with(b"\r\n") {
            return Err(FtpReplyError::Invalid);
        }
        if let Some(code) = expected {
            let prefix = format!("{code:03} ");
            let finished = line.starts_with(prefix.as_bytes());
            lines.push(line);
            if finished {
                return Ok(Reply { code, lines });
            }
        } else {
            // Accept bare `NNN\r\n` replies as well as `NNN text` (C33).
            if line.len() < 5
                || !line[..3].iter().all(u8::is_ascii_digit)
                || !(b'1'..=b'5').contains(&line[0])
                || !(line.len() == 5 || matches!(line[3], b' ' | b'-'))
            {
                return Err(FtpReplyError::Invalid);
            }
            let code = (line[0] - b'0') as u16 * 100
                + (line[1] - b'0') as u16 * 10
                + (line[2] - b'0') as u16;
            let multiline = line.len() > 5 && line[3] == b'-';
            lines.push(line);
            if !multiline {
                return Ok(Reply { code, lines });
            }
            expected = Some(code);
        }
    }
    Err(FtpReplyError::Invalid)
}

/// Parse an EPSV data port from a 229 reply. Only the port is returned: a
/// future client must connect to the control connection's peer address, not
/// an address supplied by the FTP server (avoiding passive-mode bounce).
pub fn epsv_port(reply: &Reply) -> Result<u16, FtpReplyError> {
    if reply.code != 229 {
        return Err(FtpReplyError::Invalid);
    }
    let line = reply.lines.last().ok_or(FtpReplyError::Invalid)?;
    let start = line
        .iter()
        .position(|&b| b == b'(')
        .ok_or(FtpReplyError::Invalid)?;
    let end = line[start + 1..]
        .iter()
        .position(|&b| b == b')')
        .map(|i| i + start + 1)
        .ok_or(FtpReplyError::Invalid)?;
    let value = &line[start + 1..end];
    if value.len() < 5 {
        return Err(FtpReplyError::Invalid);
    }
    let d = value[0];
    if !d.is_ascii_graphic()
        || d.is_ascii_digit()
        || value[1] != d
        || value[2] != d
        || value[value.len() - 1] != d
    {
        return Err(FtpReplyError::Invalid);
    }
    let digits = &value[3..value.len() - 1];
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err(FtpReplyError::Invalid);
    }
    let port = std::str::from_utf8(digits)
        .map_err(|_| FtpReplyError::Invalid)?
        .parse::<u16>()
        .map_err(|_| FtpReplyError::Invalid)?;
    // Privileged ports are refused: a hostile server must not aim
    // the data connection at a well-known service on the control
    // host (passive-mode bounce to e.g. SSH/SMTP).
    if port < 1024 {
        return Err(FtpReplyError::Invalid);
    }
    Ok(port)
}

/// Parse a PASV (227) reply port. Only the port is returned; callers must
/// connect to the control peer's IP, ignoring the advertised address
/// (passive-mode bounce protection, same as EPSV).
pub fn pasv_port(reply: &Reply) -> Result<u16, FtpReplyError> {
    if reply.code != 227 {
        return Err(FtpReplyError::Invalid);
    }
    let line = reply.lines.last().ok_or(FtpReplyError::Invalid)?;
    let start = line
        .iter()
        .position(|&b| b == b'(')
        .ok_or(FtpReplyError::Invalid)?;
    let end = line[start + 1..]
        .iter()
        .position(|&b| b == b')')
        .map(|i| i + start + 1)
        .ok_or(FtpReplyError::Invalid)?;
    let text = std::str::from_utf8(&line[start + 1..end]).map_err(|_| FtpReplyError::Invalid)?;
    let parts: Vec<&str> = text.split(',').collect();
    if parts.len() != 6 {
        return Err(FtpReplyError::Invalid);
    }
    let mut nums = [0u16; 6];
    for (i, part) in parts.iter().enumerate() {
        nums[i] = part
            .trim()
            .parse::<u8>()
            .map_err(|_| FtpReplyError::Invalid)? as u16;
    }
    let port = nums[4] * 256 + nums[5];
    if port < 1024 {
        return Err(FtpReplyError::Invalid);
    }
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn bare_code_reply_accepted() {
        let mut reader = Cursor::new(b"220\r\n".to_vec());
        assert_eq!(read_reply(&mut reader).unwrap().code, 220);
    }

    #[test]
    fn pasv_port_parsed() {
        let reply = Reply {
            code: 227,
            lines: vec![b"227 Entering Passive Mode (127,0,0,1,4,1)\r\n".to_vec()],
        };
        assert_eq!(pasv_port(&reply).unwrap(), 1025);
        let bounce = Reply {
            code: 227,
            lines: vec![b"227 Entering Passive Mode (127,0,0,1,0,22)\r\n".to_vec()],
        };
        assert!(pasv_port(&bounce).is_err(), "privileged port refused");
    }
}
