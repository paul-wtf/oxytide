//! The room code: 80 random bits, shown as 16 characters of Crockford's base32
//! (`K7QM-4XRT-9HCB-2WPN`). Everything about a room comes from it: the id the relay knows it by and
//! the key its messages are sealed with. It is never logged.

use jam_proto::frame::RoomId;
use sha2::Sha256;

/// Crockford's base32: no I, L, O or U, so nothing reads as something else.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Clone, PartialEq, Eq)]
pub struct Code([u8; 10]);

impl std::fmt::Debug for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Code(…)")
    }
}

impl Code {
    pub fn random() -> anyhow::Result<Self> {
        let mut b = [0u8; 10];
        getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no random numbers: {e}"))?;
        Ok(Self(b))
    }

    /// A code as people type it: any case, dashes and spaces anywhere, O for 0 and I or L for 1.
    pub fn parse(text: &str) -> Option<Self> {
        let mut bits: u128 = 0;
        let mut n = 0;
        for c in text.chars() {
            let v = match c.to_ascii_uppercase() {
                '-' | ' ' => continue,
                'O' => 0,
                'I' | 'L' => 1,
                c => ALPHABET.iter().position(|&a| char::from(a) == c)?,
            };
            n += 1;
            if n > 16 {
                return None;
            }
            bits = bits << 5 | v as u128;
        }
        if n != 16 {
            return None;
        }
        let bytes = bits.to_be_bytes();
        let mut code = [0u8; 10];
        code.copy_from_slice(&bytes[6..]);
        Some(Self(code))
    }

    /// `XXXX-XXXX-XXXX-XXXX`
    pub fn display(&self) -> String {
        let mut wide = [0u8; 16];
        wide[6..].copy_from_slice(&self.0);
        let bits = u128::from_be_bytes(wide);
        let mut out = String::with_capacity(19);
        for i in 0..16 {
            if i > 0 && i % 4 == 0 {
                out.push('-');
            }
            let v = (bits >> (5 * (15 - i))) & 31;
            // 5 bits index 32 letters
            out.push(char::from(ALPHABET[v as usize]));
        }
        out
    }

    /// What the relay knows the room by.
    pub fn room_id(&self) -> RoomId {
        let mut id = [0u8; 16];
        self.expand(b"oxytide-jam/1 room", &mut id);
        id
    }

    /// What the room's messages are sealed with; it never leaves the app.
    pub fn room_key(&self) -> [u8; 32] {
        let mut key = [0u8; 32];
        self.expand(b"oxytide-jam/1 key", &mut key);
        key
    }

    /// What Discord groups the jam's members by (32 hex digits); it cannot be turned back into
    /// the code or the room's id.
    pub fn party_id(&self) -> String {
        let mut id = [0u8; 16];
        self.expand(b"oxytide-jam/1 discord party", &mut id);
        id.iter().fold(String::with_capacity(32), |mut hex, b| {
            use std::fmt::Write;
            let _ = write!(hex, "{b:02x}");
            hex
        })
    }

    /// The code as bytes, to hand on sealed to members after a kick.
    pub fn to_bytes(&self) -> [u8; 10] {
        self.0
    }

    pub fn from_bytes(b: [u8; 10]) -> Self {
        Self(b)
    }

    fn expand(&self, info: &[u8], out: &mut [u8]) {
        // at most 32 bytes, far below HKDF's limit of 255 hash lengths: this cannot fail
        let _ = hkdf::Hkdf::<Sha256>::new(None, &self.0).expand(info, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_read_back_the_way_people_type_them() {
        let c = Code::random().unwrap();
        let shown = c.display();
        assert_eq!(shown.len(), 19);
        assert_eq!(shown.matches('-').count(), 3);
        assert_eq!(Code::parse(&shown), Some(c.clone()));
        assert_eq!(Code::parse(&shown.to_lowercase()), Some(c.clone()));
        assert_eq!(Code::parse(&shown.replace('-', " ")), Some(c));
        assert_eq!(Code::parse("k7qm-4xrt 9hcb-2wpn"), Code::parse("K7QM4XRT9HCB2WPN"));
        assert!(Code::parse("K7QM4XRT9HCB2WPN").is_some());
        assert_eq!(Code::parse("O1IL4XRT9HCB2WPN"), Code::parse("0111-4XRT-9HCB-2WPN"));
        assert_eq!(Code::parse("K7QM4XRT9HCB2WP"), None, "15 characters");
        assert_eq!(Code::parse("K7QM4XRT9HCB2WPNX"), None, "17 characters");
        assert_eq!(Code::parse("U7QM4XRT9HCB2WPN"), None, "U is not in the alphabet");
        assert_eq!(Code::parse("K7QM4XRT9HCB2WP!"), None);
    }

    #[test]
    fn two_codes_are_not_the_same() {
        assert_ne!(Code::random().unwrap(), Code::random().unwrap());
    }

    #[test]
    fn the_derivation_is_fixed() {
        let c = Code([0; 10]);
        assert_eq!(c.display(), "0000-0000-0000-0000");
        assert_eq!(hex(&c.room_id()), ROOM_ID_OF_ZERO);
        assert_eq!(hex(&c.room_key()), ROOM_KEY_OF_ZERO);
    }

    #[test]
    fn the_party_id_is_the_same_for_everyone_and_gives_nothing_away() {
        let c = Code::random().unwrap();
        let id = c.party_id();
        assert_eq!(id, c.clone().party_id());
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(id, hex(&c.room_id()), "not what the relay knows the room by");
        assert!(!id.to_uppercase().contains(&c.display().replace('-', "")[..8]));
        assert_ne!(id, Code::random().unwrap().party_id());
    }

    #[test]
    fn room_id_and_key_differ() {
        let c = Code::random().unwrap();
        assert_ne!(c.room_id()[..], c.room_key()[..16]);
    }

    #[test]
    fn debug_never_shows_the_code() {
        let c = Code::random().unwrap();
        let debug = format!("{c:?}");
        assert!(!debug.contains(&c.display()));
        assert!(!debug.contains(&c.display().replace('-', "")));
    }

    fn hex(b: &[u8]) -> String {
        use std::fmt::Write;
        b.iter().fold(String::new(), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
    }

    // computed independently (Python hmac/hashlib HKDF) — they must never change, or old and new apps
    // would no longer find each other
    const ROOM_ID_OF_ZERO: &str = "692010b7c24d11280f1a9f002ed218b5";
    const ROOM_KEY_OF_ZERO: &str = "768b32deb21eb061e482689ff8ba505c18a06d778e41494dbc4c2e3b58839593";
}
