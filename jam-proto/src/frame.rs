//! The wire between jam clients and a relay: frames of a `u32` big-endian length and a body; the
//! body is a kind byte and fixed fields (big-endian), byte data last.
//!
//! The relay never sees what is played: `Send`/`Deliver` carry data sealed by the clients.

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PROTO_VERSION: u16 = 1;
/// The largest frame body: a room snapshot with a full queue fits in one.
pub const MAX_FRAME: usize = 1 << 20;
pub const DEFAULT_PORT: u16 = 7743;
pub const DISCOVERY_PORT: u16 = 7744;

/// Derived from the room code; the relay knows rooms only by it.
pub type RoomId = [u8; 16];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    NoSuchRoom = 1,
    RoomExists,
    RoomFull,
    ServerFull,
    TooOld,
    TooNew,
    RateLimited,
}

impl ErrorKind {
    const ALL: [Self; 7] = [Self::NoSuchRoom, Self::RoomExists, Self::RoomFull, Self::ServerFull, Self::TooOld, Self::TooNew, Self::RateLimited];

    fn from_byte(b: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|k| *k as u8 == b)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToServer {
    Hello { version: u16, room: RoomId, create: bool },
    Send(Vec<u8>),
    Ping { client_time: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToClient {
    /// `seq` is the last number the room gave out: everything after it reaches this client.
    Welcome { member: u32, server_time: u64, seq: u64, members: Vec<u32> },
    Joined { seq: u64, member: u32 },
    Left { seq: u64, member: u32 },
    Deliver { seq: u64, from: u32, data: Vec<u8> },
    Pong { client_time: u64, server_time: u64 },
    Error(ErrorKind),
}

/// Reads fields off a body; every getter is `None` past its end.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|[b]| b)
    }
    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_be_bytes)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_be_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_be_bytes)
    }
    fn rest(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0).to_vec()
    }
    /// The value, if nothing is left over.
    fn done<T>(&self, value: T) -> Option<T> {
        self.0.is_empty().then_some(value)
    }
}

impl ToServer {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Hello { version, room, create } => {
                out.push(1);
                out.extend_from_slice(&version.to_be_bytes());
                out.extend_from_slice(room);
                out.push(u8::from(*create));
            }
            Self::Send(data) => {
                out.reserve(1 + data.len());
                out.push(2);
                out.extend_from_slice(data);
            }
            Self::Ping { client_time } => {
                out.push(3);
                out.extend_from_slice(&client_time.to_be_bytes());
            }
        }
        out
    }

    #[must_use]
    pub fn decode(body: &[u8]) -> Option<Self> {
        let mut r = Reader(body);
        match r.u8()? {
            1 => {
                let version = r.u16()?;
                let room = r.take::<16>()?;
                let create = match r.u8()? {
                    0 => false,
                    1 => true,
                    _ => return None,
                };
                r.done(Self::Hello { version, room, create })
            }
            2 => Some(Self::Send(r.rest())),
            3 => {
                let client_time = r.u64()?;
                r.done(Self::Ping { client_time })
            }
            _ => None,
        }
    }
}

impl ToClient {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Welcome { member, server_time, seq, members } => {
                out.push(10);
                out.extend_from_slice(&member.to_be_bytes());
                out.extend_from_slice(&server_time.to_be_bytes());
                out.extend_from_slice(&seq.to_be_bytes());
                // rooms hold far fewer than 65535 members (see `Limits`)
                let n = u16::try_from(members.len()).unwrap_or(u16::MAX);
                out.extend_from_slice(&n.to_be_bytes());
                for m in members.iter().take(usize::from(n)) {
                    out.extend_from_slice(&m.to_be_bytes());
                }
            }
            Self::Joined { seq, member } | Self::Left { seq, member } => {
                out.push(if matches!(self, Self::Joined { .. }) { 11 } else { 12 });
                out.extend_from_slice(&seq.to_be_bytes());
                out.extend_from_slice(&member.to_be_bytes());
            }
            Self::Deliver { seq, from, data } => {
                out.reserve(13 + data.len());
                out.push(13);
                out.extend_from_slice(&seq.to_be_bytes());
                out.extend_from_slice(&from.to_be_bytes());
                out.extend_from_slice(data);
            }
            Self::Pong { client_time, server_time } => {
                out.push(14);
                out.extend_from_slice(&client_time.to_be_bytes());
                out.extend_from_slice(&server_time.to_be_bytes());
            }
            Self::Error(kind) => {
                out.push(15);
                out.push(*kind as u8);
            }
        }
        out
    }

    #[must_use]
    pub fn decode(body: &[u8]) -> Option<Self> {
        let mut r = Reader(body);
        match r.u8()? {
            10 => {
                let member = r.u32()?;
                let server_time = r.u64()?;
                let seq = r.u64()?;
                let n = r.u16()?;
                let members = (0..n).map(|_| r.u32()).collect::<Option<Vec<u32>>>()?;
                r.done(Self::Welcome { member, server_time, seq, members })
            }
            kind @ (11 | 12) => {
                let seq = r.u64()?;
                let member = r.u32()?;
                r.done(if kind == 11 { Self::Joined { seq, member } } else { Self::Left { seq, member } })
            }
            13 => {
                let seq = r.u64()?;
                let from = r.u32()?;
                Some(Self::Deliver { seq, from, data: r.rest() })
            }
            14 => {
                let client_time = r.u64()?;
                let server_time = r.u64()?;
                r.done(Self::Pong { client_time, server_time })
            }
            15 => {
                let kind = ErrorKind::from_byte(r.u8()?)?;
                r.done(Self::Error(kind))
            }
            _ => None,
        }
    }
}

/// One frame's body (without its length).
///
/// # Errors
/// The stream's errors; `InvalidData` for an empty or oversized frame.
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Vec<u8>> {
    let len = r.read_u32().await? as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad frame length"));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).await?;
    Ok(body)
}

/// # Errors
/// The stream's errors; `InvalidInput` for an empty or oversized body.
pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, body: &[u8]) -> io::Result<()> {
    let len = u32::try_from(body.len()).ok().filter(|&l| l > 0 && l as usize <= MAX_FRAME).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad frame length"))?;
    let mut buf = Vec::with_capacity(4 + body.len());
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(body);
    w.write_all(&buf).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_to_server() -> Vec<ToServer> {
        vec![
            ToServer::Hello { version: 1, room: [7; 16], create: true },
            ToServer::Hello { version: 65535, room: [0; 16], create: false },
            ToServer::Send(vec![1, 2, 3]),
            ToServer::Send(Vec::new()),
            ToServer::Ping { client_time: u64::MAX },
        ]
    }

    fn all_to_client() -> Vec<ToClient> {
        vec![
            ToClient::Welcome { member: 3, server_time: 99, seq: 12, members: vec![1, 2, 3] },
            ToClient::Welcome { member: 1, server_time: 0, seq: 0, members: Vec::new() },
            ToClient::Joined { seq: 5, member: 4 },
            ToClient::Left { seq: 6, member: 4 },
            ToClient::Deliver { seq: 7, from: 2, data: vec![9; 300] },
            ToClient::Pong { client_time: 1, server_time: 2 },
            ToClient::Error(ErrorKind::NoSuchRoom),
            ToClient::Error(ErrorKind::RoomExists),
            ToClient::Error(ErrorKind::RoomFull),
            ToClient::Error(ErrorKind::ServerFull),
            ToClient::Error(ErrorKind::TooOld),
            ToClient::Error(ErrorKind::TooNew),
            ToClient::Error(ErrorKind::RateLimited),
        ]
    }

    #[test]
    fn every_message_survives_a_round_trip() {
        for m in all_to_server() {
            assert_eq!(ToServer::decode(&m.encode()), Some(m));
        }
        for m in all_to_client() {
            assert_eq!(ToClient::decode(&m.encode()), Some(m));
        }
    }

    #[test]
    fn garbage_is_rejected_not_panicking() {
        assert_eq!(ToServer::decode(&[]), None);
        assert_eq!(ToClient::decode(&[]), None);
        assert_eq!(ToServer::decode(&[99]), None);
        assert_eq!(ToClient::decode(&[99]), None);
        assert_eq!(ToClient::decode(&[15, 0]), None, "unknown error kind");
        for m in all_to_server() {
            let bytes = m.encode();
            // Send may legitimately be cut anywhere after its kind (shorter data)
            if matches!(m, ToServer::Send(_)) {
                continue;
            }
            for len in 0..bytes.len() {
                assert_eq!(ToServer::decode(&bytes[..len]), None, "{len} of {}", bytes.len());
            }
            let mut longer = bytes.clone();
            longer.push(0);
            assert_eq!(ToServer::decode(&longer), None, "trailing bytes");
        }
        for m in all_to_client() {
            let bytes = m.encode();
            if matches!(m, ToClient::Deliver { .. }) {
                continue;
            }
            for len in 0..bytes.len() {
                assert_eq!(ToClient::decode(&bytes[..len]), None, "{len} of {}", bytes.len());
            }
        }
    }

    #[tokio::test]
    async fn oversized_frames_are_refused() {
        let mut wire = Vec::new();
        wire.extend_from_slice(&u32::try_from(MAX_FRAME + 1).unwrap().to_be_bytes());
        wire.extend_from_slice(&[0; 8]);
        let err = read_frame(&mut wire.as_slice()).await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

        let empty = 0u32.to_be_bytes();
        let err = read_frame(&mut empty.as_slice()).await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn frames_round_trip_over_a_stream() {
        let mut wire = Vec::new();
        write_frame(&mut wire, b"hello").await.unwrap();
        write_frame(&mut wire, &[1; 1000]).await.unwrap();
        let mut r = wire.as_slice();
        assert_eq!(read_frame(&mut r).await.unwrap(), b"hello");
        assert_eq!(read_frame(&mut r).await.unwrap(), vec![1; 1000]);
    }
}
