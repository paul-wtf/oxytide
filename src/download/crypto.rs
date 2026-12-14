//! The format of downloaded songs, `OXD1`: the audio, encrypted and authenticated in chunks.
//!
//! ```text
//! header   "OXD1" | track id (u64 LE) | nonce prefix (16 random bytes)          28 bytes
//! chunk i  XChaCha20-Poly1305(64 KiB of audio) | tag                           64 KiB + 16
//! last     the same with 0 to 64 KiB of audio, marked as the last one
//! ```
//!
//! Each chunk's nonce is the prefix followed by its number, and its associated data is the header,
//! its number and whether it is the last one. So a changed byte, chunks swapped or copied from
//! another file, a file cut short or with chunks added are all noticed when that chunk is read,
//! and a chunk can be read on its own (for seeking). The key is derived from the installation's
//! `cache.key` and the account, so the files can be played only by this installation and account.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::AeadInOut;
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use sha2::{Digest, Sha256};

const MAGIC: &[u8; 4] = b"OXD1";
pub const HEADER: usize = 28;
pub const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;
const RECORD: usize = CHUNK + TAG;

/// The key for one account's downloads.
#[derive(Clone, PartialEq)]
pub struct Key([u8; 32]);

impl Key {
    /// HKDF-SHA256 of the installation key, bound to the account.
    pub fn derive(install: &[u8; 32], user_id: u64) -> Self {
        let mut info = b"oxytide downloads v1".to_vec();
        info.extend_from_slice(&user_id.to_le_bytes());
        let mut key = [0u8; 32];
        // 32 bytes are far below HKDF's limit of 255 hash lengths: this cannot fail
        let _ = hkdf::Hkdf::<Sha256>::new(None, install).expand(&info, &mut key);
        Self(key)
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&self.0.into())
    }
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(…)")
    }
}

fn nonce(header: &[u8; HEADER], index: u64) -> XNonce {
    let mut n = [0u8; 24];
    n[..16].copy_from_slice(&header[12..28]);
    n[16..].copy_from_slice(&index.to_le_bytes());
    n.into()
}

fn aad(header: &[u8; HEADER], index: u64, last: bool) -> [u8; HEADER + 9] {
    let mut a = [0u8; HEADER + 9];
    a[..HEADER].copy_from_slice(header);
    a[HEADER..HEADER + 8].copy_from_slice(&index.to_le_bytes());
    a[HEADER + 8] = u8::from(last);
    a
}

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the downloaded file is damaged or belongs to another account")
}

/// Writes a download; the file gets its final name only when it is complete.
pub struct Writer {
    file: File,
    part: PathBuf,
    path: PathBuf,
    header: [u8; HEADER],
    cipher: XChaCha20Poly1305,
    index: u64,
    buf: Vec<u8>,
    hash: Sha256,
    len: u64,
}

impl Writer {
    /// Continue `<path>.part` where it stopped (or begin it). The audio already in it, which is
    /// checked on the way, is how far the download is.
    pub fn open(path: &Path, key: &Key, track_id: u64) -> io::Result<Self> {
        let part = part_path(path);
        if let Some(dir) = path.parent() {
            crate::fsx::create_private_dir(dir)?;
        }
        let cipher = key.cipher();
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&part)?;
        let mut header = [0u8; HEADER];
        let mut hash = Sha256::new();
        let mut index = 0u64;
        let fresh = file.read_exact(&mut header).is_err() || &header[..4] != MAGIC || header[4..12] != track_id.to_le_bytes();
        if fresh {
            header[..4].copy_from_slice(MAGIC);
            header[4..12].copy_from_slice(&track_id.to_le_bytes());
            getrandom::fill(&mut header[12..]).map_err(|e| io::Error::other(format!("no random numbers: {e}")))?;
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&header)?;
        } else {
            // keep the whole chunks that are right; a chunk cut off in a crash is dropped
            let mut record = vec![0u8; RECORD];
            loop {
                if file.read_exact(&mut record).is_err() {
                    break;
                }
                let (body, tag) = record.split_at_mut(CHUNK);
                let ok = cipher
                    .decrypt_inout_detached(&nonce(&header, index), &aad(&header, index, false), body.into(), tag[..].try_into().map_err(|_| damaged())?)
                    .is_ok();
                if !ok {
                    break;
                }
                hash.update(&*body);
                index += 1;
            }
            let keep = HEADER as u64 + index * RECORD as u64;
            file.set_len(keep)?;
            file.seek(SeekFrom::Start(keep))?;
        }
        Ok(Self { file, part, path: path.to_path_buf(), header, cipher, index, buf: Vec::with_capacity(CHUNK), hash, len: index * CHUNK as u64 })
    }

    /// Bytes of audio in the file so far: where the download goes on.
    pub fn len(&self) -> u64 {
        self.len + self.buf.len() as u64
    }

    /// Bytes of audio kept on disk (a resumed download starts from here).
    pub fn written(&self) -> u64 {
        self.len
    }

    pub fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let take = (CHUNK - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() == CHUNK {
                self.seal(false)?;
            }
        }
        Ok(())
    }

    fn seal(&mut self, last: bool) -> io::Result<()> {
        self.hash.update(&self.buf);
        let n = self.buf.len() as u64;
        let tag = self
            .cipher
            .encrypt_inout_detached(&nonce(&self.header, self.index), &aad(&self.header, self.index, last), self.buf.as_mut_slice().into())
            .map_err(|_| io::Error::other("encryption failed"))?;
        self.file.write_all(&self.buf)?;
        self.file.write_all(&tag)?;
        self.buf.clear();
        self.index += 1;
        self.len += n;
        Ok(())
    }

    /// Seal the last chunk, put the file on disk and give it its name. Returns the length of the
    /// audio and its SHA-256.
    pub fn finish(mut self) -> io::Result<(u64, String)> {
        self.seal(true)?;
        self.file.sync_all()?;
        drop(self.file);
        std::fs::rename(&self.part, &self.path)?;
        Ok((self.len, hex(&self.hash.finalize())))
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

pub fn part_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".part");
    PathBuf::from(name)
}

/// Reads a download as the plain audio, checking each chunk as it is read.
pub struct Reader {
    file: File,
    header: [u8; HEADER],
    cipher: XChaCha20Poly1305,
    /// Length of the audio.
    len: u64,
    chunks: u64,
    pos: u64,
    /// The chunk in `buf`.
    loaded: Option<u64>,
    buf: Vec<u8>,
}

impl Reader {
    pub fn open(path: &Path, key: &Key, track_id: u64) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let mut header = [0u8; HEADER];
        file.read_exact(&mut header)?;
        if &header[..4] != MAGIC || header[4..12] != track_id.to_le_bytes() {
            return Err(damaged());
        }
        let body = file.metadata()?.len().checked_sub(HEADER as u64).ok_or_else(damaged)?;
        // every chunk has its tag; the last one may hold no audio at all
        let chunks = body.div_ceil(RECORD as u64).max(1);
        let len = body.checked_sub(chunks * TAG as u64).ok_or_else(damaged)?;
        let mut reader = Self { file, header, cipher: key.cipher(), len, chunks, pos: 0, loaded: None, buf: Vec::with_capacity(RECORD) };
        // the last chunk says whether the file is whole (and the key the right one)
        reader.load(chunks - 1)?;
        Ok(reader)
    }

    #[cfg(test)]
    pub fn len(&self) -> u64 {
        self.len
    }

    fn load(&mut self, index: u64) -> io::Result<()> {
        if self.loaded == Some(index) {
            return Ok(());
        }
        self.loaded = None;
        let last = index + 1 == self.chunks;
        let size = if last { (self.len - index * CHUNK as u64) as usize + TAG } else { RECORD };
        self.buf.resize(size, 0);
        self.file.seek(SeekFrom::Start(HEADER as u64 + index * RECORD as u64))?;
        self.file.read_exact(&mut self.buf)?;
        let (body, tag) = self.buf.split_at_mut(size - TAG);
        self.cipher
            .decrypt_inout_detached(&nonce(&self.header, index), &aad(&self.header, index, last), body.into(), tag[..].try_into().map_err(|_| damaged())?)
            .map_err(|_| damaged())?;
        self.buf.truncate(size - TAG);
        self.loaded = Some(index);
        Ok(())
    }

    /// Read the whole file once, checking every chunk; returns the SHA-256 of the audio.
    #[cfg(test)]
    pub fn verify(&mut self) -> io::Result<String> {
        let mut hash = Sha256::new();
        for i in 0..self.chunks {
            self.load(i)?;
            hash.update(&self.buf);
        }
        Ok(hex(&hash.finalize()))
    }
}

impl Read for Reader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || out.is_empty() {
            return Ok(0);
        }
        let index = self.pos / CHUNK as u64;
        self.load(index)?;
        let at = (self.pos - index * CHUNK as u64) as usize;
        let n = (self.buf.len() - at).min(out.len());
        out[..n].copy_from_slice(&self.buf[at..at + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = pos.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        Ok(self.pos)
    }
}

impl symphonia::core::io::MediaSource for Reader {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 300) as u8).collect()
    }

    fn write(path: &Path, key: &Key, id: u64, data: &[u8]) -> (u64, String) {
        let mut w = Writer::open(path, key, id).unwrap();
        for piece in data.chunks(10_000) {
            w.write(piece).unwrap();
        }
        w.finish().unwrap()
    }

    fn read_all(path: &Path, key: &Key, id: u64) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        Reader::open(path, key, id)?.read_to_end(&mut out)?;
        Ok(out)
    }

    #[test]
    fn round_trips_any_length_and_reads_anywhere() {
        let dir = tempdir();
        let key = Key::derive(&[3; 32], 42);
        for n in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK + 777] {
            let path = dir.join(format!("{n}.oxa"));
            let data = audio(n);
            let (len, hash) = write(&path, &key, 9, &data);
            assert_eq!(len, n as u64);
            assert_eq!(hash, hex(&Sha256::digest(&data)));
            assert_eq!(read_all(&path, &key, 9).unwrap(), data);
            let mut r = Reader::open(&path, &key, 9).unwrap();
            assert_eq!(r.len(), n as u64);
            assert_eq!(r.verify().unwrap(), hash);
            if n > 100 {
                let at = n as u64 - 50;
                r.seek(SeekFrom::Start(at)).unwrap();
                let mut tail = Vec::new();
                r.read_to_end(&mut tail).unwrap();
                assert_eq!(tail, &data[at as usize..]);
            }
        }
    }

    #[test]
    fn changes_cuts_and_other_keys_are_noticed() {
        let dir = tempdir();
        let key = Key::derive(&[3; 32], 42);
        let path = dir.join("a.oxa");
        let data = audio(3 * CHUNK + 10);
        write(&path, &key, 9, &data);
        let good = std::fs::read(&path).unwrap();

        // another account, another installation, another track
        assert!(read_all(&path, &Key::derive(&[3; 32], 43), 9).is_err());
        assert!(read_all(&path, &Key::derive(&[4; 32], 42), 9).is_err());
        assert!(read_all(&path, &key, 10).is_err());

        // one flipped bit
        let mut bad = good.clone();
        bad[HEADER + CHUNK + 5] ^= 1;
        std::fs::write(&path, &bad).unwrap();
        assert!(read_all(&path, &key, 9).is_err());

        // cut after a whole chunk: the last one now is not marked as the last
        std::fs::write(&path, &good[..HEADER + 2 * RECORD]).unwrap();
        assert!(Reader::open(&path, &key, 9).is_err());

        // two chunks swapped
        let mut swapped = good.clone();
        let (a, b) = (HEADER, HEADER + RECORD);
        let first = good[a..a + RECORD].to_vec();
        swapped[a..a + RECORD].copy_from_slice(&good[b..b + RECORD]);
        swapped[b..b + RECORD].copy_from_slice(&first);
        std::fs::write(&path, &swapped).unwrap();
        assert!(read_all(&path, &key, 9).is_err());
    }

    #[test]
    fn a_broken_off_download_goes_on_from_its_whole_chunks() {
        let dir = tempdir();
        let key = Key::derive(&[3; 32], 42);
        let path = dir.join("b.oxa");
        let data = audio(5 * CHUNK + 123);
        let mut w = Writer::open(&path, &key, 9).unwrap();
        w.write(&data[..2 * CHUNK + 500]).unwrap();
        drop(w);
        // a crash in the middle of a chunk
        let part = part_path(&path);
        let size = std::fs::metadata(&part).unwrap().len();
        std::fs::OpenOptions::new().append(true).open(&part).unwrap().write_all(&[1, 2, 3]).unwrap();
        assert_eq!(size, (HEADER + 2 * RECORD) as u64);

        let mut w = Writer::open(&path, &key, 9).unwrap();
        assert_eq!(w.written(), 2 * CHUNK as u64);
        w.write(&data[2 * CHUNK..]).unwrap();
        let (len, hash) = w.finish().unwrap();
        assert_eq!(len, data.len() as u64);
        assert_eq!(hash, hex(&Sha256::digest(&data)));
        assert_eq!(read_all(&path, &key, 9).unwrap(), data);
        assert!(!part.exists());
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oxytide-oxd-{}-{}", std::process::id(), rand_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rand_suffix() -> u64 {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).unwrap();
        u64::from_le_bytes(b)
    }
}
