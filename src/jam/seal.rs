//! Sealing what is said in a room, so that only people with the code can read it and nobody (not
//! the relay either) can replay or alter it.
//!
//! A sealed message is `nonce(24) ‖ XChaCha20-Poly1305(room key, nonce, room id ‖ epoch, inner)`
//! with `inner = sender(8) ‖ counter(8) ‖ message`. The nonce is random: it does not depend on
//! numbers the relay hands out. Each sender counts its messages; older counts are refused.

use std::collections::HashMap;

use chacha20poly1305::aead::AeadInOut;
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use jam_proto::frame::RoomId;
use sha2::Sha256;

use super::code::Code;

/// Who sent a message: random per person and room, kept when they reconnect.
pub type SenderId = [u8; 8];

/// Senders an opener keeps track of; a room has at most 16 people, and some come back.
pub const MAX_SENDERS: usize = 64;

const NONCE: usize = 24;
const TAG: usize = 16;
const HEADER: usize = 16;

fn random<const N: usize>() -> anyhow::Result<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no random numbers: {e}"))?;
    Ok(b)
}

fn aad(room: &RoomId, epoch: u32) -> [u8; 20] {
    let mut a = [0u8; 20];
    a[..16].copy_from_slice(room);
    a[16..].copy_from_slice(&epoch.to_be_bytes());
    a
}

fn seal_with(cipher: &XChaCha20Poly1305, aad: &[u8], mut body: Vec<u8>) -> anyhow::Result<Vec<u8>> {
    let nonce: [u8; NONCE] = random()?;
    let tag = cipher.encrypt_inout_detached(&XNonce::from(nonce), aad, body.as_mut_slice().into()).map_err(|_| anyhow::anyhow!("sealing failed"))?;
    let mut out = Vec::with_capacity(NONCE + body.len() + TAG);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&body);
    out.extend_from_slice(&tag);
    Ok(out)
}

fn open_with(cipher: &XChaCha20Poly1305, aad: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < NONCE + TAG {
        return None;
    }
    let (nonce, rest) = data.split_at(NONCE);
    let (body, tag) = rest.split_at(rest.len() - TAG);
    let nonce: [u8; NONCE] = nonce.try_into().ok()?;
    let mut body = body.to_vec();
    cipher.decrypt_inout_detached(&XNonce::from(nonce), aad, body.as_mut_slice().into(), tag.try_into().ok()?).ok()?;
    Some(body)
}

pub struct Sealer {
    cipher: XChaCha20Poly1305,
    aad: [u8; 20],
    me: SenderId,
    counter: u64,
}

impl Sealer {
    pub fn new(code: &Code, epoch: u32, me: SenderId) -> Self {
        Self { cipher: XChaCha20Poly1305::new(&code.room_key().into()), aad: aad(&code.room_id(), epoch), me, counter: 0 }
    }

    pub fn seal(&mut self, message: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.counter += 1;
        let mut inner = Vec::with_capacity(HEADER + message.len());
        inner.extend_from_slice(&self.me);
        inner.extend_from_slice(&self.counter.to_be_bytes());
        inner.extend_from_slice(message);
        seal_with(&self.cipher, &self.aad, inner)
    }
}

pub struct Opener {
    cipher: XChaCha20Poly1305,
    aad: [u8; 20],
    /// The last counter seen from each sender.
    seen: HashMap<SenderId, u64>,
}

impl Opener {
    pub fn new(code: &Code, epoch: u32) -> Self {
        Self { cipher: XChaCha20Poly1305::new(&code.room_key().into()), aad: aad(&code.room_id(), epoch), seen: HashMap::new() }
    }

    /// Who sent it and what; `None` for another key, a damaged or altered message, or a replay.
    pub fn open(&mut self, data: &[u8]) -> Option<(SenderId, Vec<u8>)> {
        let inner = open_with(&self.cipher, &self.aad, data)?;
        let sender: SenderId = inner.get(..8)?.try_into().ok()?;
        let counter = u64::from_be_bytes(inner.get(8..HEADER)?.try_into().ok()?);
        match self.seen.get(&sender) {
            Some(&last) if counter <= last => return None,
            None if self.seen.len() >= MAX_SENDERS => return None,
            _ => {}
        }
        self.seen.insert(sender, counter);
        Some((sender, inner[HEADER..].to_vec()))
    }
}

/// A person's key pair in one room: the room's creator hands a new code to each member, sealed
/// for that member alone, when someone is removed.
pub struct Identity {
    secret: x25519_dalek::StaticSecret,
    pub public: [u8; 32],
}

impl Identity {
    pub fn random() -> anyhow::Result<Self> {
        let secret = x25519_dalek::StaticSecret::from(random::<32>()?);
        let public = x25519_dalek::PublicKey::from(&secret).to_bytes();
        Ok(Self { secret, public })
    }

    fn cipher(&self, their_public: &[u8; 32]) -> Option<XChaCha20Poly1305> {
        let shared = self.secret.diffie_hellman(&x25519_dalek::PublicKey::from(*their_public));
        // a key that does not depend on our secret (a degenerate public key) is worthless
        if !shared.was_contributory() {
            return None;
        }
        let mut key = [0u8; 32];
        // 32 bytes are far below HKDF's limit: this cannot fail
        let _ = hkdf::Hkdf::<Sha256>::new(None, shared.as_bytes()).expand(b"oxytide-jam/1 rekey", &mut key);
        Some(XChaCha20Poly1305::new(&key.into()))
    }

    pub fn seal_to(&self, their_public: &[u8; 32], message: &[u8]) -> anyhow::Result<Vec<u8>> {
        let cipher = self.cipher(their_public).ok_or_else(|| anyhow::anyhow!("not a usable key"))?;
        seal_with(&cipher, &[], message.to_vec())
    }

    pub fn open_from(&self, their_public: &[u8; 32], data: &[u8]) -> Option<Vec<u8>> {
        open_with(&self.cipher(their_public)?, &[], data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jam::code::Code;

    const ME: SenderId = [1; 8];

    #[test]
    fn sealed_messages_open_once_and_only_with_the_code() {
        let code = Code::random().unwrap();
        let mut s = Sealer::new(&code, 0, ME);
        let mut o = Opener::new(&code, 0);
        let sealed = s.seal(b"play").unwrap();
        assert_eq!(o.open(&sealed), Some((ME, b"play".to_vec())));
        assert_eq!(o.open(&sealed), None, "a replay");

        let sealed = s.seal(b"pause").unwrap();
        assert_eq!(Opener::new(&Code::random().unwrap(), 0).open(&sealed), None, "another code");
        assert_eq!(Opener::new(&code, 1).open(&sealed), None, "another epoch");
        let mut flipped = sealed.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 1;
        assert_eq!(o.open(&flipped), None, "tampered with");
        assert_eq!(o.open(&sealed[..10]), None, "cut short");
        assert_eq!(o.open(&sealed), Some((ME, b"pause".to_vec())));
    }

    #[test]
    fn the_same_message_never_looks_the_same() {
        let code = Code::random().unwrap();
        let mut s = Sealer::new(&code, 0, ME);
        assert_ne!(s.seal(b"x").unwrap(), s.seal(b"x").unwrap());
    }

    #[test]
    fn older_counters_are_refused() {
        let code = Code::random().unwrap();
        let mut s = Sealer::new(&code, 0, ME);
        let mut o = Opener::new(&code, 0);
        let a = s.seal(b"a").unwrap();
        let b = s.seal(b"b").unwrap();
        assert!(o.open(&b).is_some());
        assert_eq!(o.open(&a), None);
    }

    #[test]
    fn senders_are_kept_apart() {
        let code = Code::random().unwrap();
        let mut one = Sealer::new(&code, 0, [1; 8]);
        let mut two = Sealer::new(&code, 0, [2; 8]);
        let mut o = Opener::new(&code, 0);
        let a = one.seal(b"a").unwrap();
        let b = two.seal(b"b").unwrap();
        assert_eq!(o.open(&b).map(|m| m.0), Some([2; 8]));
        assert_eq!(o.open(&a).map(|m| m.0), Some([1; 8]), "another sender's counter is its own");
    }

    #[test]
    fn the_number_of_senders_is_bounded() {
        let code = Code::random().unwrap();
        let mut o = Opener::new(&code, 0);
        for i in 0..MAX_SENDERS {
            let id = u64::try_from(i).unwrap().to_be_bytes();
            assert!(o.open(&Sealer::new(&code, 0, id).seal(b"hi").unwrap()).is_some());
        }
        assert_eq!(o.open(&Sealer::new(&code, 0, [0xff; 8]).seal(b"hi").unwrap()), None);
    }

    #[test]
    fn a_rekey_only_opens_for_its_recipient() {
        let a = Identity::random().unwrap();
        let b = Identity::random().unwrap();
        let c = Identity::random().unwrap();
        let sealed = a.seal_to(&b.public, b"new code").unwrap();
        assert_eq!(b.open_from(&a.public, &sealed), Some(b"new code".to_vec()));
        assert_eq!(c.open_from(&a.public, &sealed), None);
        assert_eq!(b.open_from(&c.public, &sealed), None, "not from c");
    }
}
