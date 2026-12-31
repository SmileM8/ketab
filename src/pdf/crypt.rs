//! PDF standard security handler.
//!
//! Ketab opens documents that are encrypted with an empty password (the
//! common "permissions only" case): RC4 40/128, AES-128 and AES-256, revisions
//! 2 through 6. A document with a real password is rejected with a clear error
//! instead of being rendered as garbage.
//!
//! The algorithms follow ISO 32000 (algorithms 3.1, 3.2, 3.4-3.6, 3.11, 3.12
//! and 2.B). AES is done block by block so no platform library is needed.

use aes::cipher::{Block, BlockDecrypt, BlockEncrypt, BlockSizeUser, KeyInit};
use aes::{Aes128, Aes256};
use md5::{Digest, Md5};
use sha2::{Sha256, Sha384, Sha512};

/// Password padding string from the PDF specification (Algorithm 3.2).
const PADDING: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
    0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    String,
    Stream,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Identity,
    Rc4,
    Aes128,
    Aes256,
}

pub struct Params {
    pub v: i32,
    pub r: i32,
    pub length_bits: i32,
    pub p: i32,
    pub o: Vec<u8>,
    pub u: Vec<u8>,
    pub oe: Vec<u8>,
    pub ue: Vec<u8>,
    pub id0: Vec<u8>,
    pub encrypt_metadata: bool,
    /// Resolved `/CFM` of `/StmF` and `/StrF` for V 4 and 5.
    pub stream_method: Option<String>,
    pub string_method: Option<String>,
}

pub struct SecurityHandler {
    key: Vec<u8>,
    v: i32,
    stream: Method,
    string: Method,
    encrypt_metadata: bool,
}

impl SecurityHandler {
    /// Build a handler and authenticate the empty password. `Err` means the
    /// file needs a password (or uses an unsupported handler).
    pub fn new(params: Params) -> Result<SecurityHandler, String> {
        if params.v < 1 {
            return Err("PDF uses an unknown security handler".into());
        }
        let stream = method_for(&params, params.stream_method.as_deref());
        let string = method_for(&params, params.string_method.as_deref());
        let key = if params.v >= 5 {
            recover_key_v5(&params)?
        } else {
            recover_key_v4(&params)?
        };
        Ok(SecurityHandler {
            key,
            v: params.v,
            stream,
            string,
            encrypt_metadata: params.encrypt_metadata,
        })
    }

    pub fn encrypt_metadata(&self) -> bool {
        self.encrypt_metadata
    }

    /// Decrypt one string or stream belonging to object `num`/`gen`.
    pub fn decrypt(&self, num: u32, gen: u16, kind: Kind, data: &[u8]) -> Result<Vec<u8>, String> {
        let method = if kind == Kind::Stream {
            self.stream
        } else {
            self.string
        };
        if method == Method::Identity {
            return Ok(data.to_vec());
        }
        let key = if self.v >= 5 {
            self.key.clone()
        } else {
            object_key(&self.key, num, gen, method == Method::Aes128)
        };
        match method {
            Method::Rc4 => Ok(rc4(&key, data)),
            Method::Aes128 | Method::Aes256 => aes_decrypt(&key, data),
            Method::Identity => Ok(data.to_vec()),
        }
    }
}

fn method_for(params: &Params, cfm: Option<&str>) -> Method {
    if params.v < 4 {
        return Method::Rc4;
    }
    match cfm.unwrap_or("Identity") {
        "V2" => Method::Rc4,
        "AESV2" => Method::Aes128,
        "AESV3" => Method::Aes256,
        "Identity" | "" => Method::Identity,
        _ => Method::Identity,
    }
}

fn padded(password: &[u8]) -> Vec<u8> {
    let mut out = password[..password.len().min(32)].to_vec();
    out.extend_from_slice(&PADDING[out.len()..]);
    out
}

fn md5(data: &[u8]) -> Vec<u8> {
    let mut h = Md5::new();
    h.update(data);
    h.finalize().to_vec()
}

fn iterate_md5(data: &[u8], iterations: usize, n: usize) -> Vec<u8> {
    let n = n.clamp(5, 16).min(16);
    let mut d = md5(data);
    for _ in 0..iterations {
        d = md5(&d[..n.min(d.len())]);
    }
    d.truncate(n);
    d
}

fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    if key.is_empty() {
        return data.to_vec();
    }
    let mut s = [0u8; 256];
    for (i, v) in s.iter_mut().enumerate() {
        *v = i as u8;
    }
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    let mut out = Vec::with_capacity(data.len());
    for &b in data {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[i as usize]);
        s.swap(i as usize, j as usize);
        let k = s[(s[i as usize].wrapping_add(s[j as usize])) as usize];
        out.push(b ^ k);
    }
    out
}

fn iterate_rc4(data: &mut [u8], key: &[u8], iterations: usize, reverse: bool) {
    for i in 0..iterations {
        let x = if reverse {
            (iterations - 1 - i) as u8
        } else {
            i as u8
        };
        let round: Vec<u8> = key.iter().map(|&b| b ^ x).collect();
        let out = rc4(&round, data);
        data.copy_from_slice(&out);
    }
}

fn sha256(data: &[u8]) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().to_vec()
}

fn sha384(data: &[u8]) -> Vec<u8> {
    let mut h = Sha384::new();
    h.update(data);
    h.finalize().to_vec()
}

fn sha512(data: &[u8]) -> Vec<u8> {
    let mut h = Sha512::new();
    h.update(data);
    h.finalize().to_vec()
}

/// AES in CBC mode without padding. `data` must be a whole number of blocks.
fn aes_cbc(data: &[u8], key: &[u8], encrypt: bool, iv: &[u8]) -> Option<Vec<u8>> {
    if !data.len().is_multiple_of(16) || iv.len() < 16 {
        return None;
    }
    let mut chain = [0u8; 16];
    chain.copy_from_slice(&iv[..16]);
    let mut out = Vec::with_capacity(data.len());
    match key.len() {
        16 => cbc_blocks(
            &Aes128::new_from_slice(key).ok()?,
            data,
            encrypt,
            &mut chain,
            &mut out,
        ),
        32 => cbc_blocks(
            &Aes256::new_from_slice(key).ok()?,
            data,
            encrypt,
            &mut chain,
            &mut out,
        ),
        _ => return None,
    }
    Some(out)
}

fn cbc_blocks<C>(cipher: &C, data: &[u8], encrypt: bool, chain: &mut [u8; 16], out: &mut Vec<u8>)
where
    C: BlockEncrypt + BlockDecrypt + BlockSizeUser<BlockSize = aes::cipher::consts::U16>,
{
    for chunk in data.chunks(16) {
        let mut block: Block<C> = Block::<C>::clone_from_slice(chunk);
        if encrypt {
            for i in 0..16 {
                block[i] ^= chain[i];
            }
            cipher.encrypt_block(&mut block);
            chain.copy_from_slice(&block);
            out.extend_from_slice(&block);
        } else {
            let cipher_text = block;
            cipher.decrypt_block(&mut block);
            for i in 0..16 {
                out.push(block[i] ^ chain[i]);
            }
            chain.copy_from_slice(&cipher_text);
        }
    }
}

/// AES payload with the 16 byte IV prefix and PKCS#7 padding.
fn aes_decrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 32 {
        return Err("encrypted data is too short".into());
    }
    let iv = &data[..16];
    let mut out = aes_cbc(&data[16..], key, false, iv).ok_or("AES key or block size is invalid")?;
    let pad = *out.last().ok_or("AES payload is empty")? as usize;
    if pad == 0 || pad > 16 || pad > out.len() {
        return Err("AES padding is invalid".into());
    }
    out.truncate(out.len() - pad);
    Ok(out)
}

fn hash_v5(password: &[u8], salt: &[u8], udata: &[u8], r: i32) -> Vec<u8> {
    let mut k = {
        let mut h = Sha256::new();
        h.update(password);
        h.update(salt);
        h.update(udata);
        h.finalize().to_vec()
    };
    if r < 6 {
        return k;
    }
    let mut round = 0u32;
    loop {
        round += 1;
        let mut k1 = Vec::with_capacity((password.len() + k.len() + udata.len()) * 64);
        for _ in 0..64 {
            k1.extend_from_slice(password);
            k1.extend_from_slice(&k);
            k1.extend_from_slice(udata);
        }
        let e = match aes_cbc(&k1, &k[..16], true, &k[16..32]) {
            Some(e) => e,
            None => return Vec::new(),
        };
        let sum: u32 = e[..16].iter().map(|&b| b as u32).sum::<u32>() % 3;
        k = match sum {
            0 => sha256(&e),
            1 => sha384(&e),
            _ => sha512(&e),
        };
        if round >= 64 && (*e.last().unwrap_or(&0) as u32) <= round - 32 {
            break;
        }
        if round > 10_000 {
            // Corrupt data should not hang the renderer.
            return Vec::new();
        }
    }
    k.truncate(32);
    k
}

/// V 5/6: recover the file key stored in `/UE` (or `/OE`) with an empty password.
fn recover_key_v5(p: &Params) -> Result<Vec<u8>, String> {
    if p.u.len() < 48 || p.o.len() < 48 || p.ue.len() < 32 || p.oe.len() < 32 {
        return Err("PDF encryption dictionary is incomplete".into());
    }
    let empty: &[u8] = b"";
    // Empty user password?
    if hash_v5(empty, &p.u[32..40], empty, p.r) == p.u[..32] {
        let intermediate = hash_v5(empty, &p.u[40..48], empty, p.r);
        return aes_cbc(&p.ue[..32], &intermediate, false, &[0u8; 16])
            .ok_or_else(|| "cannot recover the PDF key".into());
    }
    // Empty owner password?
    if hash_v5(empty, &p.o[32..40], &p.u[..48], p.r) == p.o[..32] {
        let intermediate = hash_v5(empty, &p.o[40..48], &p.u[..48], p.r);
        return aes_cbc(&p.oe[..32], &intermediate, false, &[0u8; 16])
            .ok_or_else(|| "cannot recover the PDF key".into());
    }
    Err("this PDF needs a password".into())
}

/// R 2-4: derive the key from the empty password (or an owner password that
/// happens to be empty and reveals the user password).
fn recover_key_v4(p: &Params) -> Result<Vec<u8>, String> {
    if p.o.len() < 32 || p.u.len() < 16 {
        return Err("PDF encryption dictionary is incomplete".into());
    }
    let n = if p.r == 2 {
        5
    } else {
        (p.length_bits / 8).clamp(5, 16) as usize
    };
    let key = derive_key_v4(b"", p, n);
    if check_user_v4(&key, p) {
        return Ok(key);
    }
    // Owner password path: decrypt /O to recover the user password, then
    // authenticate with that. An empty owner password is enough for this.
    let okey = iterate_md5(&padded(b""), if p.r >= 3 { 50 } else { 0 }, n);
    // /O holds a 32-byte user password; decrypt all of it with the owner key.
    let ulen = 32.min(p.o.len());
    let mut user = vec![0u8; ulen];
    user.copy_from_slice(&p.o[..ulen]);
    iterate_rc4(&mut user, &okey, if p.r >= 3 { 20 } else { 1 }, true);
    let key = derive_key_v4(&user, p, n);
    if check_user_v4(&key, p) {
        return Ok(key);
    }
    Err("this PDF needs a password".into())
}

fn derive_key_v4(password: &[u8], p: &Params, n: usize) -> Vec<u8> {
    let mut data = padded(password);
    data.extend_from_slice(&p.o);
    data.extend_from_slice(&(p.p as u32).to_le_bytes());
    data.extend_from_slice(&p.id0);
    if p.r >= 4 && !p.encrypt_metadata {
        data.extend_from_slice(&[0xFF; 4]);
    }
    iterate_md5(&data, if p.r >= 3 { 50 } else { 0 }, n)
}

fn check_user_v4(key: &[u8], p: &Params) -> bool {
    let calc = if p.r == 2 {
        rc4(key, &padded(b""))
    } else {
        let mut d = md5(&[padded(b""), p.id0.clone()].concat());
        iterate_rc4(&mut d, key, 20, false);
        d
    };
    let n = if p.r == 2 {
        key.len().min(p.u.len())
    } else {
        16
    };
    p.u.len() >= n && calc.len() >= n && p.u[..n] == calc[..n]
}

/// Per-object key (Algorithm 3.1). AES adds the "sAlT" marker.
fn object_key(file_key: &[u8], num: u32, gen: u16, aes: bool) -> Vec<u8> {
    let mut data = file_key.to_vec();
    data.push(num as u8);
    data.push((num >> 8) as u8);
    data.push((num >> 16) as u8);
    data.push(gen as u8);
    data.push((gen >> 8) as u8);
    if aes {
        data.extend_from_slice(b"sAlT");
    }
    let mut d = md5(&data);
    let n = (file_key.len() + 5 + if aes { 4 } else { 0 }).min(16);
    d.truncate(n);
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc4_matches_known_vector() {
        // RC4 key "Key", plaintext "Plaintext" -> BBF316E8D940AF0AD3
        let out = rc4(b"Key", b"Plaintext");
        assert_eq!(
            out,
            vec![0xBB, 0xF3, 0x16, 0xE8, 0xD9, 0x40, 0xAF, 0x0A, 0xD3]
        );
    }

    #[test]
    fn aes_round_trip_cbc() {
        let key = [7u8; 32];
        let iv = [3u8; 16];
        let mut data = b"sixteen byte msg".to_vec(); // 16 bytes
        let enc = aes_cbc(&data, &key, true, &iv).unwrap();
        let dec = aes_cbc(&enc, &key, false, &iv).unwrap();
        assert_eq!(dec, data);
        data.truncate(12);
    }
}
