//! Experimental prefix-verifying FTP resume writer; not wired to any job.
//!
//! This avoids blindly trusting a partial file or server restart offset by
//! comparing a complete fresh server response with the existing prefix before
//! appending. It retransfers the prefix and is not an identity/authenticity
//! guarantee: plaintext FTP content can be changed in transit. Callers must
//! independently establish exclusive access, safe handle-relative file opening,
//! byte limits, final server success, persistence and publication semantics.
use std::io::{self, Read, Seek, SeekFrom, Write};

/// Owns an already-open, exclusively held partial file or equivalent buffer.
/// The stream must have exactly `prefix_len` existing bytes. No truncation or
/// filename opening is performed here.
pub struct PrefixVerifiedWriter<T> {
    inner: T,
    prefix_len: u64,
    compared: u64,
    failed: bool,
}
impl<T: Read + Write + Seek> PrefixVerifiedWriter<T> {
    pub fn new(mut inner: T, prefix_len: u64) -> io::Result<Self> {
        if inner.seek(SeekFrom::End(0))? != prefix_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "partial length changed",
            ));
        }
        inner.seek(SeekFrom::Start(0))?;
        Ok(Self {
            inner,
            prefix_len,
            compared: 0,
            failed: false,
        })
    }
    /// Only call after EOF and the FTP final success response. A short server
    /// response does not validate a longer local partial and must not publish.
    pub fn finish(mut self) -> io::Result<T> {
        if self.failed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "resume writer previously failed",
            ));
        }
        if self.compared != self.prefix_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "remote content ended before the partial prefix",
            ));
        }
        self.inner.flush()?;
        Ok(self.inner)
    }
}
impl<T: Read + Write + Seek> Write for PrefixVerifiedWriter<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.failed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "resume writer previously failed",
            ));
        }
        let remaining = self.prefix_len - self.compared;
        let compare = remaining.min(buf.len() as u64) as usize;
        let mut checked = 0;
        let mut scratch = [0u8; 8192];
        while checked < compare {
            let take = (compare - checked).min(scratch.len());
            if let Err(error) = self.inner.read_exact(&mut scratch[..take]) {
                self.failed = true;
                return Err(error);
            }
            if scratch[..take] != buf[checked..checked + take] {
                self.failed = true;
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FTP response differs from the existing prefix",
                ));
            }
            checked += take;
            self.compared += take as u64;
        }
        if compare < buf.len() {
            if let Err(error) = self.inner.write_all(&buf[compare..]) {
                self.failed = true;
                return Err(error);
            }
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "resume writer previously failed",
            ));
        }
        if let Err(error) = self.inner.flush() {
            self.failed = true;
            return Err(error);
        }
        Ok(())
    }
}
