//! Bounded BEP 9 over a directly supplied TCP peer. No tracker or DHT lookup.
use crate::{
    magnet_metadata::MetadataAssembler,
    metainfo::Metainfo,
    security::{self, Value},
    TorrentError,
};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};
const MAX_FRAME: usize = 128 * 1024;
const MAX_FRAMES: usize = 10_000;
fn bad(s: &str) -> TorrentError {
    TorrentError::Rejected(s.into())
}
fn failed(e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Failed(e.to_string())
}
struct Peer {
    stream: TcpStream,
    deadline: Instant,
    frames: usize,
}
impl Peer {
    fn time_left(&self) -> Result<Duration, TorrentError> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|t| !t.is_zero())
            .ok_or_else(|| failed("metadata deadline exceeded"))
    }
    fn read(&mut self, mut buf: &mut [u8]) -> Result<(), TorrentError> {
        while !buf.is_empty() {
            self.stream
                .set_read_timeout(Some(self.time_left()?))
                .map_err(failed)?;
            let n = self.stream.read(buf).map_err(failed)?;
            if n == 0 {
                return Err(failed("peer closed connection"));
            }
            buf = &mut buf[n..];
        }
        Ok(())
    }
    fn write(&mut self, mut buf: &[u8]) -> Result<(), TorrentError> {
        while !buf.is_empty() {
            self.stream
                .set_write_timeout(Some(self.time_left()?))
                .map_err(failed)?;
            let n = self.stream.write(buf).map_err(failed)?;
            if n == 0 {
                return Err(failed("peer closed connection"));
            }
            buf = &buf[n..];
        }
        Ok(())
    }
    fn frame(&mut self) -> Result<Vec<u8>, TorrentError> {
        self.frames += 1;
        if self.frames > MAX_FRAMES {
            return Err(bad("peer frame limit exceeded"));
        }
        let mut len = [0; 4];
        self.read(&mut len)?;
        let len = u32::from_be_bytes(len) as usize;
        if len > MAX_FRAME {
            return Err(bad("peer frame exceeds limit"));
        }
        let mut frame = vec![0; len];
        self.read(&mut frame)?;
        Ok(frame)
    }
    fn send_ext(&mut self, id: u8, payload: &[u8]) -> Result<(), TorrentError> {
        let len = u32::try_from(payload.len() + 2).map_err(failed)?;
        self.write(&len.to_be_bytes())?;
        self.write(&[20, id])?;
        self.write(payload)
    }
}
fn dict<'a>(v: &'a Value<'a>) -> Result<&'a [(&'a [u8], Value<'a>)], TorrentError> {
    match v {
        Value::Dict(v) => Ok(v),
        _ => Err(bad("expected extension dictionary")),
    }
}
fn field<'a>(d: &'a [(&'a [u8], Value<'a>)], key: &[u8]) -> Option<&'a Value<'a>> {
    d.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
}
fn int(v: Option<&Value<'_>>) -> Result<i64, TorrentError> {
    match v {
        Some(Value::Integer(n)) => Ok(*n),
        _ => Err(bad("missing extension integer")),
    }
}
/// Connect to a known peer and validate BEP 9 data before returning it.
/// A single absolute timeout covers connection, handshake, and all frames.
/// The caller must explicitly provide an address policy. It is checked on the
/// exact socket address before the connection; this does not filter trackers,
/// DHT, incoming/PEX connections, DNS, or librqbit's own discovery path.
pub fn fetch_from_peer(
    addr: SocketAddr,
    hash: [u8; 20],
    peer_id: [u8; 20],
    timeout: Duration,
    allow: &dyn Fn(SocketAddr) -> bool,
) -> Result<(Vec<u8>, Metainfo), TorrentError> {
    if addr.port() == 0 || !allow(addr) {
        return Err(bad("metadata peer denied by address policy"));
    }
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| bad("invalid timeout"))?;
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|v| !v.is_zero())
        .ok_or_else(|| failed("metadata deadline exceeded"))?;
    let stream = TcpStream::connect_timeout(&addr, remaining).map_err(failed)?;
    let mut peer = Peer {
        stream,
        deadline,
        frames: 0,
    };
    let mut handshake = [0u8; 68];
    handshake[0] = 19;
    handshake[1..20].copy_from_slice(b"BitTorrent protocol");
    handshake[25] = 0x10;
    handshake[28..48].copy_from_slice(&hash);
    handshake[48..].copy_from_slice(&peer_id);
    peer.write(&handshake)?;
    let mut remote = [0u8; 68];
    peer.read(&mut remote)?;
    if remote[0] != 19
        || &remote[1..20] != b"BitTorrent protocol"
        || remote[25] & 0x10 == 0
        || remote[28..48] != hash
    {
        return Err(bad("invalid peer handshake or infohash"));
    }
    peer.send_ext(0, b"d1:md11:ut_metadatai1eee")?;
    let (ut_id, size) = loop {
        let msg = peer.frame()?;
        if msg.len() < 2 || msg[..2] != [20, 0] {
            continue;
        }
        let header = security::parse_bencode(&msg[2..])?;
        let top = dict(&header)?;
        let mapping = dict(field(top, b"m").ok_or_else(|| bad("missing extension mapping"))?)?;
        let ut = int(field(mapping, b"ut_metadata"))?;
        let size = int(field(top, b"metadata_size"))?;
        if !(1..=255).contains(&ut) || size <= 0 {
            return Err(bad("invalid metadata handshake"));
        }
        break (ut as u8, usize::try_from(size).map_err(failed)?);
    };
    let mut assembler = MetadataAssembler::new(size, hash)?;
    for index in 0..assembler.block_count() {
        let request = format!("d8:msg_typei0e5:piecei{index}ee");
        peer.send_ext(ut_id, request.as_bytes())?;
        loop {
            let msg = peer.frame()?;
            if msg.len() < 2 || msg[..2] != [20, 1] {
                continue;
            }
            let (header, used) = security::parse_prefix(&msg[2..])?;
            if used > 4096 {
                return Err(bad("metadata header too large"));
            }
            let header = dict(&header)?;
            let kind = int(field(header, b"msg_type"))?;
            let piece = int(field(header, b"piece"))?;
            if kind == 2 {
                return Err(bad("peer rejected metadata request"));
            }
            if kind != 1 || piece != index as i64 {
                return Err(bad("unexpected metadata block"));
            }
            if let Some(size_field) = field(header, b"total_size") {
                if int(Some(size_field))? != size as i64 {
                    return Err(bad("metadata size changed"));
                }
            }
            assembler.accept(index, &msg[2 + used..])?;
            break;
        }
    }
    assembler.finish()
}
