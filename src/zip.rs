//! Minimal ZIP reader (deflate + stored), used for CBZ comic archives and EPUB
//! books. Reading the central directory once and then only the bytes we need
//! keeps memory use flat even for very large archives.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;

pub struct Entry {
    pub name: String,
    pub method: u16,
    pub comp_size: u64,
    pub uncomp_size: u64,
    pub offset: u64,
    flags: u16,
}

pub struct Archive {
    file: Mutex<File>,
    pub entries: Vec<Entry>,
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    if o + 2 > b.len() {
        return 0;
    }
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    if o + 4 > b.len() {
        return 0;
    }
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    if o + 8 > b.len() {
        return 0;
    }
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}

/// Decode a ZIP file name. UTF-8 when the flag is set, otherwise fall back to
/// a permissive latin-1 mapping (archive names are nearly always ASCII).
fn decode_name(raw: &[u8], flags: u16) -> String {
    if flags & 0x800 != 0 {
        return String::from_utf8_lossy(raw).into_owned();
    }
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => raw.iter().map(|&b| b as char).collect(),
    }
}

impl Archive {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut file = File::open(path).map_err(|e| format!("cannot open archive: {e}"))?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        if size < 22 {
            return Err("not a zip archive (too small)".into());
        }
        let tail_len = size.min(1 << 20) as usize;
        file.seek(SeekFrom::End(-(tail_len as i64)))
            .map_err(|e| e.to_string())?;
        let mut tail = vec![0u8; tail_len];
        file.read_exact(&mut tail).map_err(|e| e.to_string())?;
        let tail_base = size - tail_len as u64;

        // End of central directory record.
        let mut eocd = None;
        let mut i = tail_len.saturating_sub(22);
        loop {
            if tail[i..].starts_with(b"PK\x05\x06") {
                eocd = Some(i);
                break;
            }
            if i == 0 {
                break;
            }
            i -= 1;
        }
        let eocd = eocd.ok_or("not a zip archive (no end of central directory)")?;

        let mut cd_size = u32_at(&tail, eocd + 12) as u64;
        let mut cd_offset = u32_at(&tail, eocd + 16) as u64;
        let count = u16_at(&tail, eocd + 10) as u64;
        let eocd_pos = tail_base + eocd as u64;

        // ZIP64: the locator sits right before the classic record.
        if (cd_offset == 0xFFFF_FFFF || cd_size == 0xFFFF_FFFF || count == 0xFFFF) && eocd >= 20 {
            let loc = eocd - 20;
            if tail[loc..].starts_with(b"PK\x06\x07") {
                let z64 = u64_at(&tail, loc + 8);
                if let Ok(hdr) = read_at(&mut file, z64, 56) {
                    if hdr.starts_with(b"PK\x06\x06") {
                        cd_size = u64_at(&hdr, 40);
                        cd_offset = u64_at(&hdr, 48);
                    }
                }
            }
        }

        // Archives with data prepended (self extracting, or a comic with a stub)
        // store offsets relative to the archive start; normalise them.
        let mut shift = 0u64;
        if let Some(actual) = eocd_pos.checked_sub(cd_size) {
            if actual != cd_offset && actual > cd_offset {
                shift = actual - cd_offset;
            }
        }

        let cd = read_at(&mut file, cd_offset + shift, cd_size as usize)?;
        let mut entries = Vec::new();
        let mut p = 0usize;
        while p + 46 <= cd.len() && cd[p..].starts_with(b"PK\x01\x02") {
            let flags = u16_at(&cd, p + 8);
            let method = u16_at(&cd, p + 10);
            let mut comp_size = u32_at(&cd, p + 20) as u64;
            let mut uncomp_size = u32_at(&cd, p + 24) as u64;
            let name_len = u16_at(&cd, p + 28) as usize;
            let extra_len = u16_at(&cd, p + 30) as usize;
            let comment_len = u16_at(&cd, p + 32) as usize;
            let mut offset = u32_at(&cd, p + 42) as u64;
            let name_end = p + 46 + name_len;
            if name_end > cd.len() {
                break;
            }
            let name = decode_name(&cd[p + 46..name_end], flags);

            // ZIP64 extended information extra field.
            let extra_end = (name_end + extra_len).min(cd.len());
            let mut e = name_end;
            while e + 4 <= extra_end {
                let id = u16_at(&cd, e);
                let len = u16_at(&cd, e + 2) as usize;
                let body = e + 4;
                if id == 0x0001 {
                    let mut q = body;
                    if uncomp_size == 0xFFFF_FFFF && q + 8 <= body + len {
                        uncomp_size = u64_at(&cd, q);
                        q += 8;
                    }
                    if comp_size == 0xFFFF_FFFF && q + 8 <= body + len {
                        comp_size = u64_at(&cd, q);
                        q += 8;
                    }
                    if offset == 0xFFFF_FFFF && q + 8 <= body + len {
                        offset = u64_at(&cd, q);
                    }
                }
                e = body + len;
            }

            entries.push(Entry {
                name,
                method,
                comp_size,
                uncomp_size,
                offset: offset + shift,
                flags,
            });
            p = p + 46 + name_len + extra_len + comment_len;
        }

        if entries.is_empty() {
            return Err("archive contains no entries".into());
        }
        Ok(Self {
            file: Mutex::new(file),
            entries,
        })
    }

    fn read_entry(&self, index: usize) -> Result<Vec<u8>, String> {
        let e = self.entries.get(index).ok_or("entry index out of range")?;
        if e.flags & 0x1 != 0 {
            return Err("encrypted archive entries are not supported".into());
        }
        let mut file = self.file.lock().map_err(|_| "archive lock poisoned")?;
        let hdr = read_at(&mut file, e.offset, 30)?;
        if !hdr.starts_with(b"PK\x03\x04") {
            return Err("bad local file header".into());
        }
        let name_len = u16_at(&hdr, 26) as u64;
        let extra_len = u16_at(&hdr, 28) as u64;
        let data_off = e.offset + 30 + name_len + extra_len;
        let raw = read_at(&mut file, data_off, e.comp_size as usize)?;
        match e.method {
            0 => Ok(raw),
            8 => {
                let mut out = Vec::with_capacity(e.uncomp_size as usize);
                let mut d = flate2::Decompress::new(false);
                d.decompress_vec(&raw, &mut out, flate2::FlushDecompress::Finish)
                    .map_err(|err| format!("deflate error: {err}"))?;
                Ok(out)
            }
            m => Err(format!("unsupported zip compression method {m}")),
        }
    }

    pub fn read(&self, index: usize) -> Result<Vec<u8>, String> {
        self.read_entry(index)
    }

    /// Read at most `max` bytes from the start of an entry without decoding the
    /// whole image. Used to sniff page sizes when a book opens, so a comic with
    /// pages of different dimensions still lays every page out correctly.
    pub fn read_head(&self, index: usize, max: usize) -> Result<Vec<u8>, String> {
        let e = self.entries.get(index).ok_or("entry index out of range")?;
        if e.flags & 0x1 != 0 {
            return Err("encrypted archive entries are not supported".into());
        }
        let mut file = self.file.lock().map_err(|_| "archive lock poisoned")?;
        let hdr = read_at(&mut file, e.offset, 30)?;
        if !hdr.starts_with(b"PK\x03\x04") {
            return Err("bad local file header".into());
        }
        let name_len = u16_at(&hdr, 26) as u64;
        let extra_len = u16_at(&hdr, 28) as u64;
        let data_off = e.offset + 30 + name_len + extra_len;
        match e.method {
            0 => {
                let len = e.comp_size.min(max as u64) as usize;
                read_at(&mut file, data_off, len)
            }
            8 => {
                // A bounded prefix of compressed bytes is enough for every
                // image header we can sniff, and keeps opening a 500 page
                // archive to a few megabytes of reads.
                let raw_len = e
                    .comp_size
                    .min((max.saturating_mul(8).saturating_add(4096) as u64).min(4 << 20))
                    as usize;
                let raw = read_at(&mut file, data_off, raw_len)?;
                let want = (max as u64).min(e.uncomp_size.max(1)) as usize;
                let mut out = Vec::with_capacity(want);
                let mut dec = flate2::read::DeflateDecoder::new(std::io::Cursor::new(raw));
                let _ = std::io::Read::read_to_end(&mut (&mut dec).take(want as u64), &mut out);
                Ok(out)
            }
            m => Err(format!("unsupported zip compression method {m}")),
        }
    }
}

fn read_at(file: &mut File, offset: u64, len: usize) -> Result<Vec<u8>, String> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)
        .map_err(|e| format!("short read: {e}"))?;
    Ok(buf)
}

/// Entry name without directories, used to sort comic pages naturally.
pub fn base_name(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}
