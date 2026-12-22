//! Finding a jam on the local network without any server: the app that opened the room answers
//! UDP broadcasts on port 7744 that ask for its room id, with the TCP port of its relay.
//!
//! A question is `OXJ1?` and the room id; an answer `OXJ1!`, the room id and the port (big-endian).
//! Only who knows the code knows the room id; anyone else learns nothing but that a jam exists.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jam_proto::frame::{RoomId, DISCOVERY_PORT};
use tokio::net::UdpSocket;

const ASK: &[u8; 5] = b"OXJ1?";
const ANSWER: &[u8; 5] = b"OXJ1!";
/// How long a search goes on, and how often it asks again in that time.
const SEARCH: Duration = Duration::from_secs(2);
const REPEAT: Duration = Duration::from_millis(400);

/// The rooms an app answers for (more than one for a moment after someone was removed).
pub type Rooms = Arc<Mutex<Vec<RoomId>>>;

fn question(room: &RoomId) -> [u8; 21] {
    let mut q = [0u8; 21];
    q[..5].copy_from_slice(ASK);
    q[5..].copy_from_slice(room);
    q
}

/// The port in an answer for `room`, if it is one.
fn read_answer(data: &[u8], room: &RoomId) -> Option<u16> {
    if data.len() != 23 || &data[..5] != ANSWER || &data[5..21] != room {
        return None;
    }
    Some(u16::from_be_bytes([data[21], data[22]]))
}

/// Answers questions for `rooms` with `port` until the task is dropped. `None` if the discovery
/// port is taken (by another app on this computer that hosts a jam).
pub async fn answer(rooms: Rooms, port: u16) -> Option<tokio::task::JoinHandle<()>> {
    let socket = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)).await {
        Ok(s) => s,
        Err(e) => {
            log::warn!("jam: others on this network cannot find the room: {e}");
            return None;
        }
    };
    Some(tokio::spawn(async move {
        let mut buf = [0u8; 64];
        loop {
            let Ok((n, from)) = socket.recv_from(&mut buf).await else { continue };
            let data = &buf[..n];
            if n != 21 || &data[..5] != ASK {
                continue;
            }
            let known = rooms.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|r| r[..] == data[5..]);
            if known {
                let mut a = [0u8; 23];
                a[..5].copy_from_slice(ANSWER);
                a[5..21].copy_from_slice(&data[5..]);
                a[21..].copy_from_slice(&port.to_be_bytes());
                let _ = socket.send_to(&a, from).await;
            }
        }
    }))
}

/// Asks the network for `room`; where its relay listens, or `None` after two seconds of silence.
pub async fn find(room: RoomId) -> Option<SocketAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok()?;
    let _ = socket.set_broadcast(true);
    let q = question(&room);
    let search = async {
        let mut buf = [0u8; 64];
        loop {
            // the broadcast, and this computer itself in case broadcasts do not come back to it
            for to in [Ipv4Addr::BROADCAST, Ipv4Addr::LOCALHOST] {
                let _ = socket.send_to(&q, (to, DISCOVERY_PORT)).await;
            }
            if let Ok(Ok((n, from))) = tokio::time::timeout(REPEAT, socket.recv_from(&mut buf)).await {
                if let Some(port) = read_answer(&buf[..n], &room) {
                    return SocketAddr::new(from.ip(), port);
                }
            }
        }
    };
    tokio::time::timeout(SEARCH, search).await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_only_for_the_room_asked_about() {
        let room = [3; 16];
        let mut a = Vec::from(&ANSWER[..]);
        a.extend_from_slice(&room);
        a.extend_from_slice(&7743u16.to_be_bytes());
        assert_eq!(read_answer(&a, &room), Some(7743));
        assert_eq!(read_answer(&a, &[4; 16]), None);
        assert_eq!(read_answer(&a[..22], &room), None);
        assert_eq!(&question(&room)[..5], ASK);
    }
}
