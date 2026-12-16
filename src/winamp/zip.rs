//! Just enough of ZIP to open Winamp skins (`.wsz`): the central directory, stored and deflated
//! files. Everything is bounded: the number of files, the size of each and of all together, so a
//! broken or hostile archive cannot fill the memory.

use anyhow::{bail, Context, Result};

/// Files in one archive at most (a skin has about 30).
const MAX_FILES: usize = 1024;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The files in `archive` (folders, encrypted and unknown entries are left out), each at most
/// `max_file` bytes unpacked and all of them at most `max_total`.
pub fn files(archive: &[u8], max_file: usize, max_total: usize) -> Result<Vec<(String, Vec<u8>)>> {
    // the end record is in the last 64 kB (its comment can be that long)
    let from = archive.len().saturating_sub(22 + 65_535);
    let end = (from..archive.len().saturating_sub(21))
        .rev()
        .find(|&i| u32_at(archive, i) == Some(0x0605_4b50))
        .context("not a ZIP archive")?;
    let count = usize::from(u16_at(archive, end + 10).context("short end record")?);
    let mut at = u32_at(archive, end + 16).context("short end record")? as usize;
    let mut out = Vec::new();
    let mut total = 0usize;
    for _ in 0..count.min(MAX_FILES) {
        if u32_at(archive, at) != Some(0x0201_4b50) {
            bail!("damaged directory");
        }
        let flags = u16_at(archive, at + 8).context("short entry")?;
        let method = u16_at(archive, at + 10).context("short entry")?;
        let packed = u32_at(archive, at + 20).context("short entry")? as usize;
        let size = u32_at(archive, at + 24).context("short entry")? as usize;
        let name_len = usize::from(u16_at(archive, at + 28).context("short entry")?);
        let extra_len = usize::from(u16_at(archive, at + 30).context("short entry")?);
        let comment_len = usize::from(u16_at(archive, at + 32).context("short entry")?);
        let local = u32_at(archive, at + 42).context("short entry")? as usize;
        let name = archive.get(at + 46..at + 46 + name_len).context("short entry")?;
        let name = String::from_utf8_lossy(name).replace('\\', "/");
        at += 46 + name_len + extra_len + comment_len;

        // folders, encrypted files and ZIP64 sizes are of no use for a skin
        if name.ends_with('/') || flags & 1 != 0 || packed == 0xFFFF_FFFF || size == 0xFFFF_FFFF || size > max_file {
            continue;
        }
        if total + size > max_total {
            bail!("the archive unpacks to more than {} MB", max_total / (1024 * 1024));
        }
        if u32_at(archive, local) != Some(0x0403_4b50) {
            continue;
        }
        let start = local + 30 + usize::from(u16_at(archive, local + 26).unwrap_or(0)) + usize::from(u16_at(archive, local + 28).unwrap_or(0));
        let Some(data) = archive.get(start..start + packed) else { continue };
        let bytes = match method {
            0 => data.to_vec(),
            8 => match miniz_oxide::inflate::decompress_to_vec_with_limit(data, max_file) {
                Ok(bytes) => bytes,
                Err(_) => continue,
            },
            _ => continue,
        };
        total += bytes.len();
        // the sizes in the directory can lie
        if total > max_total {
            bail!("the archive unpacks to more than {} MB", max_total / (1024 * 1024));
        }
        out.push((name, bytes));
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A ZIP archive of `files`, the first stored and the rest deflated.
    pub(crate) fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for (i, (name, data)) in files.iter().enumerate() {
            let (method, packed): (u16, Vec<u8>) = if i == 0 { (0, data.to_vec()) } else { (8, miniz_oxide::deflate::compress_to_vec(data, 6)) };
            let local = u32::try_from(out.len()).unwrap();
            let crc = 0u32;
            let header = |sig: u32, central: bool| {
                let mut h = Vec::new();
                h.extend_from_slice(&sig.to_le_bytes());
                if central {
                    h.extend_from_slice(&20u16.to_le_bytes());
                }
                h.extend_from_slice(&20u16.to_le_bytes());
                h.extend_from_slice(&0u16.to_le_bytes());
                h.extend_from_slice(&method.to_le_bytes());
                h.extend_from_slice(&[0; 4]);
                h.extend_from_slice(&crc.to_le_bytes());
                h.extend_from_slice(&u32::try_from(packed.len()).unwrap().to_le_bytes());
                h.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
                h.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
                h.extend_from_slice(&0u16.to_le_bytes());
                if central {
                    // comment length, disk, internal and external attributes
                    h.extend_from_slice(&[0; 10]);
                    h.extend_from_slice(&local.to_le_bytes());
                }
                h.extend_from_slice(name.as_bytes());
                h
            };
            out.extend(header(0x0403_4b50, false));
            out.extend(&packed);
            directory.extend(header(0x0201_4b50, true));
        }
        let at = u32::try_from(out.len()).unwrap();
        let count = u16::try_from(files.len()).unwrap();
        out.extend(&directory);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&u32::try_from(directory.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&at.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn stored_and_deflated_files_come_out_whole() {
        let big = vec![7u8; 5000];
        let zip = archive(&[("Skin/MAIN.BMP", b"hello"), ("skin\\text.bmp", &big), ("Skin/", b"")]);
        let files = files(&zip, 1 << 20, 1 << 22).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0], ("Skin/MAIN.BMP".to_string(), b"hello".to_vec()));
        assert_eq!(files[1].0, "skin/text.bmp");
        assert_eq!(files[1].1, big);
    }

    #[test]
    fn archives_that_unpack_too_far_are_refused() {
        let big = vec![0u8; 100_000];
        let zip = archive(&[("a", b"x"), ("b.bmp", &big)]);
        // one file too large: left out
        assert_eq!(files(&zip, 50_000, 1 << 22).unwrap().len(), 1);
        // all together too large: refused
        let zip = archive(&[("a", &big), ("b", &big)]);
        assert!(files(&zip, 1 << 20, 150_000).is_err());
        assert!(files(b"not a zip at all", 1 << 20, 1 << 20).is_err());
        assert!(files(&[], 1 << 20, 1 << 20).is_err());
    }
}
