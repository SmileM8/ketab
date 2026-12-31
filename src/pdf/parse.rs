//! PDF object layer: lexer, xref (classic tables and cross reference streams),
//! object streams, the common stream filters, and page tree resolution.

use super::crypt::{Kind as CryptKind, Params as CryptParams, SecurityHandler};
use crate::raster::{Affine, Rect};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub type Dict = HashMap<String, Obj>;

#[derive(Clone, Debug)]
pub enum Obj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f32),
    Name(String),
    Str(Vec<u8>),
    Array(Vec<Obj>),
    Dict(Dict),
    Ref(u32),
    Stream(Arc<Stream>),
}

#[derive(Clone, Debug)]
pub struct Stream {
    pub dict: Dict,
    pub data: Vec<u8>,
}

impl Obj {
    pub fn as_num(&self) -> Option<f32> {
        match self {
            Obj::Int(i) => Some(*i as f32),
            Obj::Real(r) => Some(*r),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Obj::Int(i) => Some(*i),
            Obj::Real(r) if r.fract() == 0.0 => Some(*r as i64),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Obj::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_name(&self) -> Option<&str> {
        match self {
            Obj::Name(n) => Some(n.as_str()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Obj]> {
        match self {
            Obj::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Obj::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&Dict> {
        match self {
            Obj::Dict(d) => Some(d),
            Obj::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    pub fn as_stream(&self) -> Option<&Arc<Stream>> {
        match self {
            Obj::Stream(s) => Some(s),
            _ => None,
        }
    }
}

/// Dictionary accessors that tolerate missing keys.
pub trait DictExt {
    fn dget(&self, key: &str) -> Option<&Obj>;
    fn num(&self, key: &str) -> Option<f32>;
    fn int(&self, key: &str) -> Option<i64>;
    fn name(&self, key: &str) -> Option<&str>;
    fn arr(&self, key: &str) -> Option<&[Obj]>;
}

impl DictExt for Dict {
    fn dget(&self, key: &str) -> Option<&Obj> {
        self.get(key)
    }

    fn num(&self, key: &str) -> Option<f32> {
        self.dget(key).and_then(|o| o.as_num())
    }

    fn int(&self, key: &str) -> Option<i64> {
        self.dget(key).and_then(|o| o.as_int())
    }

    fn name(&self, key: &str) -> Option<&str> {
        self.dget(key).and_then(|o| o.as_name())
    }

    fn arr(&self, key: &str) -> Option<&[Obj]> {
        self.dget(key).and_then(|o| o.as_array())
    }
}

// -- Lexer -------------------------------------------------------------------

pub struct Lexer<'a> {
    pub buf: &'a [u8],
    pub pos: usize,
}

fn is_ws(c: u8) -> bool {
    matches!(c, 0 | 9 | 10 | 12 | 13 | 32)
}

fn is_delim(c: u8) -> bool {
    matches!(
        c,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

impl<'a> Lexer<'a> {
    pub fn new(buf: &'a [u8], pos: usize) -> Self {
        Self { buf, pos }
    }

    #[inline]
    pub fn peek(&self) -> Option<u8> {
        self.buf.get(self.pos).copied()
    }

    pub fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if is_ws(c) {
                self.pos += 1;
            } else if c == b'%' {
                while let Some(c) = self.peek() {
                    self.pos += 1;
                    if c == b'\n' || c == b'\r' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    pub fn starts_with(&self, s: &[u8]) -> bool {
        self.buf.len() >= self.pos + s.len() && &self.buf[self.pos..self.pos + s.len()] == s
    }

    fn parse_number(&mut self) -> Option<Obj> {
        let start = self.pos;
        if self.peek() == Some(b'+') || self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let mut seen_dot = false;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.pos += 1;
            } else if c == b'.' && !seen_dot {
                seen_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        let text = std::str::from_utf8(&self.buf[start..self.pos]).ok()?;
        if text.is_empty() || text == "-" || text == "+" || text == "." || text == "-." {
            return None;
        }
        if seen_dot {
            text.parse::<f32>().ok().map(Obj::Real)
        } else {
            match text.parse::<i64>() {
                Ok(i) => Some(Obj::Int(i)),
                Err(_) => text.parse::<f32>().ok().map(Obj::Real),
            }
        }
    }

    fn parse_name(&mut self) -> Option<Obj> {
        if self.peek() != Some(b'/') {
            return None;
        }
        self.pos += 1;
        let start = self.pos;
        while let Some(c) = self.peek() {
            if is_ws(c) || is_delim(c) {
                break;
            }
            self.pos += 1;
        }
        let mut out = String::new();
        let mut i = start;
        while i < self.pos {
            let c = self.buf[i];
            if c == b'#' && i + 2 < self.pos {
                let h = hex_val(self.buf[i + 1]);
                let l = hex_val(self.buf[i + 2]);
                if let (Some(h), Some(l)) = (h, l) {
                    out.push((h * 16 + l) as char);
                    i += 3;
                    continue;
                }
            }
            out.push(c as char);
            i += 1;
        }
        Some(Obj::Name(out))
    }

    fn parse_string(&mut self) -> Option<Obj> {
        if self.peek() != Some(b'(') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        let mut depth = 1usize;
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                b'\\' => {
                    let e = self.peek()?;
                    self.pos += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut v = (e - b'0') as u32;
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(d) if (b'0'..=b'7').contains(&d) => {
                                        v = v * 8 + (d - b'0') as u32;
                                        self.pos += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push((v & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'(' => {
                    depth += 1;
                    out.push(c);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(c);
                }
                other => out.push(other),
            }
        }
        Some(Obj::Str(out))
    }

    fn parse_hex_string(&mut self) -> Option<Obj> {
        if self.peek() != Some(b'<') || self.buf.get(self.pos + 1) == Some(&b'<') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        let mut hi: Option<u8> = None;
        while let Some(c) = self.peek() {
            self.pos += 1;
            if c == b'>' {
                break;
            }
            if let Some(v) = hex_val(c) {
                match hi {
                    None => hi = Some(v),
                    Some(h) => {
                        out.push(h * 16 + v);
                        hi = None;
                    }
                }
            }
        }
        if let Some(h) = hi {
            out.push(h * 16);
        }
        Some(Obj::Str(out))
    }
}

pub fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Parse one object starting at `pos`.
pub fn parse_obj(buf: &[u8], pos: usize, depth: u32) -> Option<(Obj, usize)> {
    if depth > 64 {
        return None;
    }
    let mut lx = Lexer::new(buf, pos);
    lx.skip_ws();
    let c = lx.peek()?;
    match c {
        b'/' => lx.parse_name().map(|o| (o, lx.pos)),
        b'(' => lx.parse_string().map(|o| (o, lx.pos)),
        b'<' => {
            if buf.get(lx.pos + 1) == Some(&b'<') {
                lx.pos += 2;
                let mut dict = Dict::new();
                loop {
                    lx.skip_ws();
                    match lx.peek() {
                        None => break,
                        Some(b'>') => {
                            if buf.get(lx.pos + 1) == Some(&b'>') {
                                lx.pos += 2;
                            } else {
                                lx.pos += 1;
                            }
                            break;
                        }
                        Some(b'/') => {
                            let key = match lx.parse_name() {
                                Some(Obj::Name(n)) => n,
                                _ => break,
                            };
                            let (val, np) = parse_obj(buf, lx.pos, depth + 1)?;
                            lx.pos = np;
                            dict.insert(key, val);
                        }
                        Some(_) => {
                            // Junk inside a dictionary: skip a token and retry.
                            lx.pos += 1;
                        }
                    }
                }
                Some((Obj::Dict(dict), lx.pos))
            } else {
                lx.parse_hex_string().map(|o| (o, lx.pos))
            }
        }
        b'[' => {
            lx.pos += 1;
            let mut items = Vec::new();
            loop {
                lx.skip_ws();
                match lx.peek() {
                    None => break,
                    Some(b']') => {
                        lx.pos += 1;
                        break;
                    }
                    Some(_) => match parse_obj(buf, lx.pos, depth + 1) {
                        Some((o, np)) => {
                            items.push(o);
                            lx.pos = np;
                        }
                        None => break,
                    },
                }
            }
            Some((Obj::Array(items), lx.pos))
        }
        b'+' | b'-' | b'.' | b'0'..=b'9' => {
            let (num, np) = {
                let o = lx.parse_number()?;
                (o, lx.pos)
            };
            // Possible indirect reference: "12 0 R".
            if let Obj::Int(n) = &num {
                let mut probe = Lexer::new(buf, np);
                probe.skip_ws();
                let p2 = probe.pos;
                if let Some(Obj::Int(_gen)) = probe.parse_number() {
                    probe.skip_ws();
                    if probe.starts_with(b"R")
                        && !probe
                            .buf
                            .get(probe.pos + 1)
                            .map(|c| !is_ws(*c) && !is_delim(*c))
                            .unwrap_or(false)
                        && *n >= 0
                    {
                        return Some((Obj::Ref(*n as u32), probe.pos + 1));
                    }
                }
                let _ = p2;
            }
            Some((num, np))
        }
        _ => {
            // Keywords: true / false / null / R
            let start = lx.pos;
            while let Some(c) = lx.peek() {
                if is_ws(c) || is_delim(c) {
                    break;
                }
                lx.pos += 1;
            }
            let word = &buf[start..lx.pos];
            match word {
                b"true" => Some((Obj::Bool(true), lx.pos)),
                b"false" => Some((Obj::Bool(false), lx.pos)),
                b"null" => Some((Obj::Null, lx.pos)),
                _ => None,
            }
        }
    }
}

// -- Xref --------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Loc {
    Offset { off: u32, gen: u16 },
    InStream { stream: u32, index: u32 },
    Free,
}

pub struct Page {
    pub resources: Dict,
    pub contents: Vec<Arc<Stream>>,
    pub media: Rect,
    /// Maps PDF user space (y up, origin bottom left) to page space (y down).
    pub user_to_page: Affine,
    pub rotate: i32,
}

pub struct Doc {
    pub data: Arc<Vec<u8>>,
    xref: HashMap<u32, Loc>,
    trailer: Dict,
    cache: Mutex<HashMap<u32, Obj>>,
    objstm: Mutex<HashMap<u32, Arc<ObjStm>>>,
    pages: Vec<Arc<Page>>,
    pub title: String,
    pub encrypted: bool,
    security: Option<SecurityHandler>,
    encrypt_num: Option<u32>,
}

struct ObjStm {
    data: Vec<u8>,
    offsets: Vec<(u32, u32)>,
    first: usize,
}

impl Doc {
    pub fn open(path: &std::path::Path) -> Result<Doc, String> {
        let bytes =
            std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Self::from_bytes(bytes, crate::util::file_name(path))
    }

    pub fn from_bytes(bytes: Vec<u8>, title: String) -> Result<Doc, String> {
        let mut doc = Doc {
            data: Arc::new(bytes),
            xref: HashMap::new(),
            trailer: Dict::new(),
            cache: Mutex::new(HashMap::new()),
            objstm: Mutex::new(HashMap::new()),
            pages: Vec::new(),
            title,
            encrypted: false,
            security: None,
            encrypt_num: None,
        };
        if !doc.data.starts_with(b"%PDF") {
            // Some generators put junk first; only complain if the header is
            // nowhere in the first kilobyte.
            let head = &doc.data[..doc.data.len().min(1024)];
            if !head.windows(4).any(|w| w == b"%PDF") {
                return Err("not a PDF file".into());
            }
        }
        doc.encrypted = doc.detect_encryption();
        let _ = doc.load_xref();
        // `Root` is an indirect reference, so it is never a dictionary: check
        // for the entry itself. Testing `sub("Root")` was always `None`, which
        // made every file run `reconstruct` and replace a perfectly good
        // catalog with a random dictionary from the xref.
        if doc.trailer.dget("Root").is_none() {
            doc.reconstruct();
        }
        if doc.encrypted || doc.trailer.dget("Encrypt").is_some() {
            doc.setup_encryption()?;
        }
        doc.load_pages()?;
        Ok(doc)
    }

    fn detect_encryption(&self) -> bool {
        let tail = &self.data[self.data.len().saturating_sub(1 << 16)..];
        tail.windows(8).any(|w| w == b"/Encrypt")
    }

    /// Build the standard security handler and authenticate the empty
    /// password. This runs after the xref is loaded and before any page or
    /// content object is fetched.
    fn setup_encryption(&mut self) -> Result<(), String> {
        let enc_obj = match self.trailer.dget("Encrypt").cloned() {
            Some(o) => o,
            None => return Ok(()),
        };
        let (enc_num, obj) = match enc_obj {
            Obj::Ref(n) => (Some(n), self.get_obj(n)),
            other => (None, other),
        };
        let dict = obj
            .as_dict()
            .cloned()
            .ok_or("invalid /Encrypt dictionary")?;
        if dict.name("Filter").unwrap_or("Standard") != "Standard" {
            return Err("unsupported PDF security handler".into());
        }
        let get_bytes = |key: &str| -> Vec<u8> {
            self.rget(&dict, key)
                .and_then(|o| o.as_bytes().map(|b| b.to_vec()))
                .unwrap_or_default()
        };
        let o = get_bytes("O");
        let u = get_bytes("U");
        let oe = get_bytes("OE");
        let ue = get_bytes("UE");
        let v = self.rget(&dict, "V").and_then(|o| o.as_int()).unwrap_or(0) as i32;
        let r = self.rget(&dict, "R").and_then(|o| o.as_int()).unwrap_or(0) as i32;
        let length_bits = self
            .rget(&dict, "Length")
            .and_then(|o| o.as_int())
            .unwrap_or(40) as i32;
        let p = self.rget(&dict, "P").and_then(|o| o.as_int()).unwrap_or(0) as i32;
        let encrypt_metadata = self
            .rget(&dict, "EncryptMetadata")
            .and_then(|o| o.as_bool())
            .unwrap_or(true);
        let id0 = self
            .trailer
            .arr("ID")
            .and_then(|a| a.first())
            .and_then(|o| o.as_bytes())
            .map(|b| b.to_vec())
            .unwrap_or_default();
        let stream_method = resolve_cf(self, &dict, "StmF");
        let string_method = resolve_cf(self, &dict, "StrF");
        let params = CryptParams {
            v,
            r,
            length_bits,
            p,
            o,
            u,
            oe,
            ue,
            id0,
            encrypt_metadata,
            stream_method,
            string_method,
        };
        let handler = SecurityHandler::new(params).map_err(|e| format!("encrypted PDF: {e}"))?;
        self.encrypt_num = enc_num;
        self.security = Some(handler);
        self.encrypted = true;
        // The catalog scan in `reconstruct` may have cached objects while the
        // file was still treated as plaintext. Drop them so they are decrypted.
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
        if let Ok(mut stm) = self.objstm.lock() {
            stm.clear();
        }
        Ok(())
    }

    fn decrypt_object(&self, num: u32, gen: u16, obj: Obj) -> Obj {
        let handler = match &self.security {
            Some(h) => h,
            None => return obj,
        };
        if self.encrypt_num == Some(num) {
            return obj;
        }
        self.decrypt_value(handler, num, gen, obj)
    }

    fn decrypt_value(&self, handler: &SecurityHandler, num: u32, gen: u16, obj: Obj) -> Obj {
        match obj {
            Obj::Str(s) => match handler.decrypt(num, gen, CryptKind::String, &s) {
                Ok(d) => Obj::Str(d),
                Err(_) => Obj::Str(s),
            },
            Obj::Array(a) => Obj::Array(
                a.into_iter()
                    .map(|o| self.decrypt_value(handler, num, gen, o))
                    .collect(),
            ),
            Obj::Dict(d) => Obj::Dict(
                d.into_iter()
                    .map(|(k, v)| (k, self.decrypt_value(handler, num, gen, v)))
                    .collect(),
            ),
            Obj::Stream(s) => {
                let is_xref = matches!(s.dict.name("Type"), Some("XRef") | Some("XRefStm"));
                let is_meta =
                    s.dict.name("Type") == Some("Metadata") && !handler.encrypt_metadata();
                let dict = match self.decrypt_value(handler, num, gen, Obj::Dict(s.dict.clone())) {
                    Obj::Dict(d) => d,
                    _ => s.dict.clone(),
                };
                let data = if is_xref || is_meta {
                    s.data.clone()
                } else {
                    handler
                        .decrypt(num, gen, CryptKind::Stream, &s.data)
                        .unwrap_or_else(|_| s.data.clone())
                };
                Obj::Stream(Arc::new(Stream { dict, data }))
            }
            other => other,
        }
    }

    fn find_startxref(&self) -> Option<usize> {
        let n = self.data.len();
        let from = n.saturating_sub(1 << 16);
        let tail = &self.data[from..];
        let idx = tail.windows(9).rposition(|w| w == b"startxref")?;
        let mut lx = Lexer::new(&self.data, from + idx + 9);
        lx.skip_ws();
        match lx.parse_number() {
            Some(Obj::Int(i)) if i >= 0 => Some(i as usize),
            _ => None,
        }
    }

    fn load_xref(&mut self) -> bool {
        let mut offset = match self.find_startxref() {
            Some(o) => o,
            None => return false,
        };
        let mut seen = 0;
        while seen < 64 {
            seen += 1;
            if offset >= self.data.len() {
                return false;
            }
            let mut lx = Lexer::new(&self.data, offset);
            lx.skip_ws();
            let ok = if lx.starts_with(b"xref") {
                self.parse_xref_table(lx.pos + 4)
            } else {
                self.parse_xref_stream(offset)
            };
            if !ok {
                return false;
            }
            let mut prev = self.trailer.int("Prev");
            let stm = self.trailer.int("XRefStm");
            if let Some(s) = stm {
                if s > 0 && (s as usize) < self.data.len() {
                    self.parse_xref_stream(s as usize);
                }
            }
            if self.trailer.int("Size").is_none() {
                // keep going anyway
            }
            match prev.take() {
                Some(p) if p > 0 && (p as usize) < self.data.len() => offset = p as usize,
                _ => {
                    return true;
                }
            }
        }
        true
    }

    fn parse_xref_table(&mut self, start: usize) -> bool {
        let mut lx = Lexer::new(&self.data, start);
        loop {
            lx.skip_ws();
            if lx.starts_with(b"trailer") {
                lx.pos += 7;
                if let Some((Obj::Dict(d), _)) = parse_obj(&self.data, lx.pos, 0) {
                    for (k, v) in d {
                        self.trailer.entry(k).or_insert(v);
                    }
                    return true;
                }
                return false;
            }
            let first = match lx.parse_number() {
                Some(Obj::Int(i)) => i,
                _ => return false,
            };
            lx.skip_ws();
            let count = match lx.parse_number() {
                Some(Obj::Int(i)) => i,
                _ => return false,
            };
            lx.skip_ws();
            for i in 0..count.max(0) as usize {
                lx.skip_ws();
                let off = match lx.parse_number() {
                    Some(Obj::Int(i)) => i,
                    _ => return false,
                };
                lx.skip_ws();
                let gen = lx
                    .parse_number()
                    .and_then(|o| o.as_int())
                    .unwrap_or(0)
                    .max(0) as u16;
                lx.skip_ws();
                let kind = lx.peek();
                if let Some(c) = kind {
                    lx.pos += 1;
                    let num = first.max(0) as u32 + i as u32;
                    match c {
                        b'n' => {
                            // Newest section wins: `load_xref` walks the /Prev
                            // chain from the end of the file backwards, so an
                            // entry already present is from a newer revision and
                            // must not be clobbered by an older one. Overwriting
                            // made incrementally saved files resolve pages to
                            // their stale revisions, which scrambles page order
                            // and content.
                            self.xref.entry(num).or_insert(Loc::Offset {
                                off: off.max(0) as u32,
                                gen,
                            });
                        }
                        b'f' => {
                            self.xref.entry(num).or_insert(Loc::Free);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn parse_xref_stream(&mut self, offset: usize) -> bool {
        let (obj, _) = match parse_indirect(&self.data, offset) {
            Some(v) => v,
            None => return false,
        };
        let stm = match obj {
            Obj::Stream(s) => s,
            _ => return false,
        };
        if stm.dict.name("Type") != Some("XRef") && stm.dict.name("Type") != Some("XRefStm") {
            return false;
        }
        for (k, v) in stm.dict.iter() {
            self.trailer.entry(k.clone()).or_insert_with(|| v.clone());
        }
        let widths: Vec<usize> = stm
            .dict
            .arr("W")
            .map(|a| {
                a.iter()
                    .map(|o| o.as_int().unwrap_or(0).max(0) as usize)
                    .collect()
            })
            .unwrap_or_default();
        if widths.len() < 3 {
            return false;
        }
        let data = match self.decode_filters(&stm.dict, &stm.data) {
            Ok(d) => d,
            Err(_) => return false,
        };
        let wsum: usize = widths.iter().sum();
        if wsum == 0 {
            return false;
        }
        let size = stm.dict.int("Size").unwrap_or(0).max(0) as usize;
        let index: Vec<i64> = match stm.dict.arr("Index") {
            Some(a) => a.iter().map(|o| o.as_int().unwrap_or(0)).collect(),
            None => vec![0, size as i64],
        };
        let mut p = 0usize;
        let mut pair = 0usize;
        while pair + 1 < index.len() {
            let first = index[pair].max(0) as u32;
            let count = index[pair + 1].max(0) as usize;
            for i in 0..count {
                if p + wsum > data.len() {
                    return true;
                }
                let f1 = read_field(&data[p..], widths[0]);
                let f2 = read_field(&data[p + widths[0]..], widths[1]);
                let f3 = read_field(&data[p + widths[0] + widths[1]..], widths[2]);
                p += wsum;
                let kind = if widths[0] == 0 { 1 } else { f1 };
                let num = first + i as u32;
                match kind {
                    0 => {
                        self.xref.entry(num).or_insert(Loc::Free);
                    }
                    1 => {
                        self.xref.entry(num).or_insert(Loc::Offset {
                            off: f2 as u32,
                            gen: f3 as u16,
                        });
                    }
                    2 => {
                        self.xref.entry(num).or_insert(Loc::InStream {
                            stream: f2 as u32,
                            index: f3 as u32,
                        });
                    }
                    _ => {}
                }
            }
            pair += 2;
        }
        true
    }

    /// Rebuild the xref by scanning for "N G obj" (broken files often need this).
    fn reconstruct(&mut self) {
        let data = self.data.clone();
        let mut offsets: HashMap<u32, u32> = HashMap::new();
        let mut i = 0usize;
        let n = data.len();
        while i + 3 < n {
            if data[i] == b'o' && data[i + 1] == b'b' && data[i + 2] == b'j' {
                // Walk back over "num gen ".
                let mut j = i;
                // skip spaces before 'obj'
                let mut k = j;
                while k > 0 && is_ws(data[k - 1]) {
                    k -= 1;
                }
                let gen_end = k;
                while k > 0 && data[k - 1].is_ascii_digit() {
                    k -= 1;
                }
                let gen_start = k;
                while k > 0 && is_ws(data[k - 1]) {
                    k -= 1;
                }
                let num_end = k;
                while k > 0 && data[k - 1].is_ascii_digit() {
                    k -= 1;
                }
                let num_start = k;
                if gen_start < gen_end && num_start < num_end {
                    if let Ok(num) = std::str::from_utf8(&data[num_start..num_end])
                        .unwrap_or("0")
                        .parse::<u32>()
                    {
                        offsets.entry(num).or_insert(num_start as u32);
                    }
                }
                j += 3;
                i = j;
            } else {
                i += 1;
            }
        }
        for (num, off) in offsets {
            self.xref.entry(num).or_insert(Loc::Offset { off, gen: 0 });
        }
        // Find a catalog and trailer dictionary.
        let mut trailer = Dict::new();
        let mut i = 0usize;
        while let Some(p) = find(&data, b"trailer", i) {
            if let Some((Obj::Dict(d), _)) = parse_obj(&data, p + 7, 0) {
                for (k, v) in d {
                    trailer.entry(k).or_insert(v);
                }
            }
            i = p + 7;
        }
        for (k, v) in trailer {
            self.trailer.entry(k).or_insert(v);
        }
        if self.trailer.dget("Root").is_none() {
            // Pick the catalog deterministically. The previous version walked a
            // HashMap, so a broken file could get a different catalog (and thus
            // a different page order) on every launch. A real /Catalog wins; a
            // dictionary that merely has /Pages is only a last resort, and the
            // lowest object number is taken when several qualify.
            let mut nums: Vec<u32> = self.xref.keys().copied().collect();
            nums.sort_unstable();
            let mut best: Option<u32> = None;
            let mut fallback: Option<u32> = None;
            for num in nums {
                if let Obj::Dict(d) = self.get_obj(num) {
                    if d.name("Type") == Some("Catalog") {
                        best = Some(num);
                        break;
                    }
                    if fallback.is_none() && d.dget("Pages").is_some() && d.dget("Type").is_none() {
                        fallback = Some(num);
                    }
                }
            }
            if let Some(num) = best.or(fallback) {
                self.trailer.entry("Root".into()).or_insert(Obj::Ref(num));
            }
        }
    }

    pub fn get_obj(&self, num: u32) -> Obj {
        if let Ok(cache) = self.cache.lock() {
            if let Some(o) = cache.get(&num) {
                return o.clone();
            }
        }
        let loc = match self.xref.get(&num) {
            Some(l) => *l,
            None => return Obj::Null,
        };
        let obj = match loc {
            Loc::Free => Obj::Null,
            Loc::Offset { off, gen } => match parse_indirect(&self.data, off as usize) {
                Some((o, _)) => self.decrypt_object(num, gen, o),
                None => Obj::Null,
            },
            Loc::InStream { stream, index } => self.get_from_objstm(stream, index),
        };
        if let Ok(mut cache) = self.cache.lock() {
            if cache.len() > 4096 {
                cache.clear();
            }
            cache.insert(num, obj.clone());
        }
        obj
    }

    fn get_from_objstm(&self, stm_num: u32, index: u32) -> Obj {
        let stm = {
            let mut guard = match self.objstm.lock() {
                Ok(g) => g,
                Err(_) => return Obj::Null,
            };
            match guard.get(&stm_num) {
                Some(s) => s.clone(),
                None => {
                    let parsed = self.build_objstm(stm_num);
                    match parsed {
                        Some(arc) => {
                            guard.insert(stm_num, arc.clone());
                            arc
                        }
                        None => return Obj::Null,
                    }
                }
            }
        };
        let (_, offset) = match stm.offsets.get(index as usize) {
            Some(v) => *v,
            None => return Obj::Null,
        };
        let pos = stm.first + offset as usize;
        match parse_obj(&stm.data, pos, 0) {
            Some((o, _)) => o,
            None => Obj::Null,
        }
    }

    fn build_objstm(&self, num: u32) -> Option<Arc<ObjStm>> {
        let obj = self.get_obj(num);
        let stm = obj.as_stream()?;
        let data = self.decode_filters(&stm.dict, &stm.data).ok()?;
        let n = stm.dict.int("N").unwrap_or(0).max(0) as usize;
        let first = stm.dict.int("First").unwrap_or(0).max(0) as usize;
        let mut lx = Lexer::new(&data, 0);
        let mut offsets = Vec::with_capacity(n);
        for _ in 0..n {
            lx.skip_ws();
            let onum = match lx.parse_number() {
                Some(Obj::Int(i)) => i,
                _ => break,
            };
            lx.skip_ws();
            let off = match lx.parse_number() {
                Some(Obj::Int(i)) => i,
                _ => break,
            };
            offsets.push((onum.max(0) as u32, off.max(0) as u32));
        }
        Some(Arc::new(ObjStm {
            data,
            offsets,
            first,
        }))
    }

    pub fn resolve(&self, obj: &Obj) -> Obj {
        match obj {
            Obj::Ref(n) => self.get_obj(*n),
            other => other.clone(),
        }
    }

    /// Resolve and fetch a dictionary member.
    pub fn rget(&self, dict: &Dict, key: &str) -> Option<Obj> {
        dict.dget(key).map(|o| self.resolve(o))
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn page(&self, i: usize) -> Option<Arc<Page>> {
        self.pages.get(i).cloned()
    }

    fn load_pages(&mut self) -> Result<(), String> {
        let root = match self.trailer.dget("Root") {
            Some(r) => self.resolve(r),
            None => return Err("PDF has no document catalog".into()),
        };
        let root_dict = root
            .as_dict()
            .ok_or("document catalog is not a dictionary")?;
        let mut pages = Vec::new();
        if let Some(node) = self.rget(root_dict, "Pages") {
            let mut guard = 0;
            self.walk_pages(&node, &Dict::new(), &mut pages, &mut guard, 0);
        }
        if pages.is_empty() {
            // Fall back to any object that looks like a page. Object numbers
            // are scanned in ascending order so the result is stable from run
            // to run; hash order would shuffle the book on every launch.
            let mut nums: Vec<u32> = self.xref.keys().copied().collect();
            nums.sort_unstable();
            for num in nums {
                if let Obj::Dict(d) = self.get_obj(num) {
                    if d.name("Type") == Some("Page") {
                        let page = self.build_page(&d, &Dict::new());
                        pages.push(page);
                        if pages.len() > 20000 {
                            break;
                        }
                    }
                }
            }
        }
        if pages.is_empty() {
            return Err("PDF contains no pages".into());
        }
        self.pages = pages;
        Ok(())
    }

    fn walk_pages(
        &self,
        node: &Obj,
        inherited: &Dict,
        out: &mut Vec<Arc<Page>>,
        guard: &mut u32,
        depth: u32,
    ) {
        if *guard > 200_000 || depth > 64 || out.len() > 20000 {
            return;
        }
        *guard += 1;
        let dict = match node.as_dict() {
            Some(d) => d,
            None => return,
        };
        let mut inh = inherited.clone();
        for key in ["Resources", "MediaBox", "CropBox", "Rotate"] {
            if let Some(v) = dict.dget(key) {
                inh.insert(key.into(), v.clone());
            }
        }
        let kids = match dict.dget("Kids") {
            Some(Obj::Array(a)) => a.clone(),
            _ => {
                if dict.dget("Contents").is_some() || dict.name("Type") == Some("Page") {
                    out.push(self.build_page(dict, &inh));
                }
                return;
            }
        };
        for kid in kids {
            let resolved = self.resolve(&kid);
            self.walk_pages(&resolved, &inh, out, guard, depth + 1);
        }
    }

    fn build_page(&self, dict: &Dict, inherited: &Dict) -> Arc<Page> {
        let mut merged = dict.clone();
        for (k, v) in inherited {
            merged.entry(k.clone()).or_insert(v.clone());
        }
        let (media, user_to_page) = self.media_box(&merged);
        let rotate = self
            .rget(&merged, "Rotate")
            .and_then(|o| o.as_int())
            .unwrap_or(0)
            .rem_euclid(360) as i32;
        let resources = self
            .rget(&merged, "Resources")
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_default();
        let mut contents = Vec::new();
        if let Some(c) = self.rget(&merged, "Contents") {
            match c {
                Obj::Stream(s) => contents.push(s),
                Obj::Array(a) => {
                    for item in a {
                        if let Obj::Stream(s) = self.resolve(&item) {
                            contents.push(s);
                        }
                    }
                }
                _ => {}
            }
        }
        Arc::new(Page {
            resources,
            contents,
            media,
            user_to_page,
            rotate,
        })
    }

    fn media_box(&self, dict: &Dict) -> (Rect, Affine) {
        let read = |key: &str| -> Option<[f32; 4]> {
            let arr = self
                .rget(dict, key)
                .and_then(|o| o.as_array().map(|a| a.to_vec()))?;
            let v: Vec<f32> = arr.iter().filter_map(|o| o.as_num()).collect();
            if v.len() < 4 {
                return None;
            }
            let (x0, y0, x1, y1) = (
                v[0].min(v[2]),
                v[1].min(v[3]),
                v[0].max(v[2]),
                v[1].max(v[3]),
            );
            let (w, h) = (x1 - x0, y1 - y0);
            if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 || w > 40000.0 || h > 40000.0
            {
                return None;
            }
            Some([x0, y0, x1, y1])
        };
        match read("CropBox").or_else(|| read("MediaBox")) {
            Some([x0, _y0, x1, y1]) => {
                let (w, h) = (x1 - x0, y1 - _y0);
                (
                    Rect::new(0.0, 0.0, w, h),
                    Affine::new(1.0, 0.0, 0.0, -1.0, -x0, y1),
                )
            }
            None => (
                Rect::new(0.0, 0.0, 612.0, 792.0),
                Affine::new(1.0, 0.0, 0.0, -1.0, 0.0, 792.0),
            ),
        }
    }

    pub fn decode_filters(&self, dict: &Dict, raw: &[u8]) -> Result<Vec<u8>, String> {
        let filters: Vec<String> = match dict.dget("Filter") {
            Some(Obj::Name(n)) => vec![n.clone()],
            Some(Obj::Array(a)) => a
                .iter()
                .filter_map(|o| o.as_name().map(|s| s.to_string()))
                .collect(),
            _ => Vec::new(),
        };
        let parms: Vec<Obj> = match dict.dget("DecodeParms") {
            Some(Obj::Array(a)) => a.clone(),
            Some(o) => vec![o.clone()],
            None => Vec::new(),
        };
        let mut data = raw.to_vec();
        for (i, f) in filters.iter().enumerate() {
            let parm = parms.get(i);
            data = match f.as_str() {
                "FlateDecode" | "Fl" => {
                    let inflated = inflate(&data)?;
                    apply_predictor(inflated, parm, &|o| self.resolve(o))
                }
                "LZWDecode" | "LZW" => {
                    let out = lzw_decode(&data)?;
                    apply_predictor(out, parm, &|o| self.resolve(o))
                }
                "ASCIIHexDecode" | "AHx" => ascii_hex(&data),
                "ASCII85Decode" | "A85" => ascii85(&data)?,
                "RunLengthDecode" | "RL" => run_length(&data),
                other => return Err(format!("unsupported filter {other}")),
            };
        }
        Ok(data)
    }

    /// Decode an image stream into a pixmap.
    pub fn decode_image_stream(&self, stm: &Stream) -> Result<crate::raster::Pixmap, String> {
        let filters: Vec<String> = match stm.dict.dget("Filter") {
            Some(Obj::Name(n)) => vec![n.clone()],
            Some(Obj::Array(a)) => a
                .iter()
                .filter_map(|o| o.as_name().map(|s| s.to_string()))
                .collect(),
            _ => Vec::new(),
        };
        let last = filters.last().map(|s| s.as_str()).unwrap_or("");
        if last == "DCTDecode" || last == "DCT" {
            return crate::decode::decode_bytes(&stm.data);
        }
        if last == "JPXDecode" {
            return Err("JPEG2000 images are not supported".into());
        }
        if last == "CCITTFaxDecode" || last == "CCF" || last == "JBIG2Decode" {
            return Err("fax encoded images are not supported".into());
        }
        let data = self.decode_filters(&stm.dict, &stm.data)?;
        let w = stm.dict.int("Width").unwrap_or(0).max(0) as usize;
        let h = stm.dict.int("Height").unwrap_or(0).max(0) as usize;
        if w == 0 || h == 0 || w > 20000 || h > 20000 {
            return Err("image has an unusable size".into());
        }
        let bpc = stm.dict.int("BitsPerComponent").unwrap_or(8).clamp(1, 16) as usize;
        let cs_obj = self.rget(&stm.dict, "ColorSpace");
        let space = ColorSpace::from_obj(self, &cs_obj);
        let ncomp = space.components();
        let decode: Option<Vec<Obj>> = stm
            .dict
            .arr("Decode")
            .map(|a| a.iter().map(|o| self.resolve(o)).collect());
        let palette: Vec<[u8; 3]> = match &space {
            ColorSpace::Indexed { table, .. } => table.clone(),
            _ => Vec::new(),
        };
        let row_bytes = (w * ncomp * bpc).div_ceil(8);
        if data.len() < row_bytes {
            return Err("image data is truncated".into());
        }
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            let row_start = y * row_bytes;
            if row_start + row_bytes > data.len() {
                break;
            }
            let row = &data[row_start..row_start + row_bytes];
            for x in 0..w {
                let mut comp = [0.0f32; 4];
                for (c, slot) in comp.iter_mut().enumerate().take(ncomp.min(4)) {
                    let v = read_sample(row, x * ncomp + c, bpc);
                    let maxv = ((1u32 << bpc) - 1) as f32;
                    let mut value = v as f32 / maxv.max(1.0);
                    if let Some(dec) = &decode {
                        if let (Some(a), Some(b)) = (
                            dec.get(c * 2).and_then(|o| o.as_num()),
                            dec.get(c * 2 + 1).and_then(|o| o.as_num()),
                        ) {
                            value = a + value * (b - a);
                        }
                    }
                    *slot = value.clamp(0.0, 1.0) * 255.0;
                }
                let px = match &space {
                    ColorSpace::Gray => [comp[0], comp[0], comp[0]],
                    ColorSpace::Rgb => [comp[0], comp[1], comp[2]],
                    ColorSpace::Cmyk => {
                        let k = comp[3] / 255.0;
                        [
                            (1.0 - comp[0] / 255.0) * (1.0 - k) * 255.0,
                            (1.0 - comp[1] / 255.0) * (1.0 - k) * 255.0,
                            (1.0 - comp[2] / 255.0) * (1.0 - k) * 255.0,
                        ]
                    }
                    ColorSpace::Indexed { .. } => {
                        let e = palette.get(comp[0] as usize).copied().unwrap_or([0, 0, 0]);
                        [e[0] as f32, e[1] as f32, e[2] as f32]
                    }
                    // Spot colours and DeviceN: push the tint through the space's
                    // own converter so a 1-component "black" separation does not
                    // come out as white.
                    ColorSpace::Separation { .. } | ColorSpace::DeviceN { .. } => {
                        let cs: Vec<f32> = (0..ncomp.min(4)).map(|c| comp[c] / 255.0).collect();
                        let rgba = space.to_rgba(&cs);
                        [rgba[0] as f32, rgba[1] as f32, rgba[2] as f32]
                    }
                };
                let i = (y * w + x) * 4;
                out[i] = px[0].clamp(0.0, 255.0) as u8;
                out[i + 1] = px[1].clamp(0.0, 255.0) as u8;
                out[i + 2] = px[2].clamp(0.0, 255.0) as u8;
                out[i + 3] = 255;
            }
        }
        let pm = crate::raster::Pixmap::from_rgba_straight(w, h, &out);
        Ok(if w.max(h) > crate::decode::MAX_EDGE as usize {
            let f = crate::decode::MAX_EDGE as f32 / w.max(h) as f32;
            crate::decode::resize(
                pm,
                ((w as f32 * f) as u32).max(1),
                ((h as f32 * f) as u32).max(1),
            )
        } else {
            pm
        })
    }

    /// Decode a soft mask (`/SMask`) into a premultiplied coverage pixmap.
    ///
    /// A soft mask is grayscale coverage, not a picture: its samples are the
    /// alpha of the image it belongs to. Decoding it as an ordinary image gives
    /// an opaque bitmap, which is why masked artwork used to paint as a solid
    /// block (a black banner where white text should show through).
    pub fn decode_soft_mask(&self, stm: &Stream) -> Result<crate::raster::Pixmap, String> {
        let filters: Vec<String> = match stm.dict.dget("Filter") {
            Some(Obj::Name(n)) => vec![n.clone()],
            Some(Obj::Array(a)) => a
                .iter()
                .filter_map(|o| o.as_name().map(|s| s.to_string()))
                .collect(),
            _ => Vec::new(),
        };
        match filters.last().map(|s| s.as_str()).unwrap_or("") {
            "DCTDecode" | "DCT" | "JPXDecode" | "CCITTFaxDecode" | "CCF" | "JBIG2Decode" => {
                return Err("unsupported soft mask encoding".into())
            }
            _ => {}
        }
        let data = self.decode_filters(&stm.dict, &stm.data)?;
        let w = stm.dict.int("Width").unwrap_or(0).max(0) as usize;
        let h = stm.dict.int("Height").unwrap_or(0).max(0) as usize;
        if w == 0 || h == 0 || w > 20000 || h > 20000 {
            return Err("soft mask has an unusable size".into());
        }
        let bpc = stm.dict.int("BitsPerComponent").unwrap_or(8).clamp(1, 16) as usize;
        let decode: Option<Vec<Obj>> = stm
            .dict
            .arr("Decode")
            .map(|a| a.iter().map(|o| self.resolve(o)).collect());
        let row_bytes = (w * bpc).div_ceil(8);
        if data.len() < row_bytes {
            return Err("soft mask data is truncated".into());
        }
        let maxv = ((1u32 << bpc) - 1) as f32;
        let mut px = Vec::with_capacity(w * h);
        for y in 0..h {
            let row_start = y * row_bytes;
            if row_start + row_bytes > data.len() {
                break;
            }
            let row = &data[row_start..row_start + row_bytes];
            for x in 0..w {
                let mut value = read_sample(row, x, bpc) as f32 / maxv.max(1.0);
                if let Some(dec) = &decode {
                    if let (Some(a), Some(b)) = (
                        dec.first().and_then(|o| o.as_num()),
                        dec.get(1).and_then(|o| o.as_num()),
                    ) {
                        value = a + value * (b - a);
                    }
                }
                let a = (value.clamp(0.0, 1.0) * 255.0).round() as u32;
                // White, premultiplied by the coverage; only alpha is read.
                px.push(a | (a << 8) | (a << 16) | (a << 24));
            }
        }
        Ok(crate::raster::Pixmap { w, h, px })
    }

    /// Undo the `/Matte` pre-compositing of an image that carries a soft mask.
    /// The spec stores such images already blended over the matte colour, so
    /// the straight colour has to be recovered before alpha blending, otherwise
    /// every masked image is tinted towards the matte (usually black).
    pub fn unmatte(
        &self,
        mask_dict: &Dict,
        img: &mut crate::raster::Pixmap,
        mask: &crate::raster::Pixmap,
    ) {
        let matte = match mask_dict.arr("Matte") {
            Some(a) => a.iter().filter_map(|o| o.as_num()).collect::<Vec<f32>>(),
            None => return,
        };
        let m: [f32; 3] = match matte.len() {
            1 => [matte[0]; 3],
            3 => [matte[0], matte[1], matte[2]],
            4 => [
                (1.0 - matte[3]) * matte[0],
                (1.0 - matte[3]) * matte[1],
                (1.0 - matte[3]) * matte[2],
            ],
            _ => return,
        };
        if m.iter().all(|v| *v <= 0.0) {
            return;
        }
        if mask.w == 0 || mask.h == 0 {
            return;
        }
        for y in 0..img.h {
            let my = ((y as f32 + 0.5) / img.h as f32 * mask.h as f32) as usize;
            let my = my.min(mask.h - 1);
            for x in 0..img.w {
                let mx = ((x as f32 + 0.5) / img.w as f32 * mask.w as f32) as usize;
                let mx = mx.min(mask.w - 1);
                let a = (mask.px[my * mask.w + mx] >> 24) as f32 / 255.0;
                if a >= 1.0 {
                    continue;
                }
                let inv = (1.0 - a) * 255.0;
                let p = img.px[y * img.w + x];
                let r = ((p & 0xFF) as f32 - m[0] * inv).max(0.0);
                let g = (((p >> 8) & 0xFF) as f32 - m[1] * inv).max(0.0);
                let b = (((p >> 16) & 0xFF) as f32 - m[2] * inv).max(0.0);
                img.px[y * img.w + x] = (r as u32).min(255)
                    | ((g as u32).min(255) << 8)
                    | ((b as u32).min(255) << 16)
                    | (((p >> 24) & 0xFF) << 24);
            }
        }
    }

    /// Decode a stencil (`/ImageMask true`) XObject. Painted pixels take the
    /// current fill colour, the rest is transparent. These masks are usually
    /// reused with several colours on one page, so they are not colour-cached.
    pub fn decode_stencil_mask(
        &self,
        stm: &Stream,
        color: crate::raster::Rgba,
    ) -> Result<crate::raster::Pixmap, String> {
        let w = stm.dict.int("Width").unwrap_or(0).max(0) as usize;
        let h = stm.dict.int("Height").unwrap_or(0).max(0) as usize;
        if w == 0 || h == 0 || w > 20000 || h > 20000 {
            return Err("image mask has an unusable size".into());
        }
        let data = self.decode_filters(&stm.dict, &stm.data)?;
        // Sample 0 paints by default; `/Decode [1 0]` flips the stencil.
        let inverted = stm
            .dict
            .arr("Decode")
            .map(|a| {
                let v: Vec<f32> = a.iter().filter_map(|o| o.as_num()).collect();
                v.len() >= 2 && v[0] > v[1]
            })
            .unwrap_or(false);
        let row_bytes = w.div_ceil(8);
        if data.len() < row_bytes * h {
            return Err("image mask data is truncated".into());
        }
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            let row = &data[y * row_bytes..(y + 1) * row_bytes];
            for x in 0..w {
                let bit = (row[x / 8] >> (7 - (x % 8))) & 1;
                if (bit == 0) ^ inverted {
                    let i = (y * w + x) * 4;
                    out[i] = color[0];
                    out[i + 1] = color[1];
                    out[i + 2] = color[2];
                    out[i + 3] = color[3];
                }
            }
        }
        let pm = crate::raster::Pixmap::from_rgba_straight(w, h, &out);
        Ok(if w.max(h) > crate::decode::MAX_EDGE as usize {
            let f = crate::decode::MAX_EDGE as f32 / w.max(h) as f32;
            crate::decode::resize(
                pm,
                ((w as f32 * f) as u32).max(1),
                ((h as f32 * f) as u32).max(1),
            )
        } else {
            pm
        })
    }
}

fn resolve_cf(doc: &Doc, enc: &Dict, key: &str) -> Option<String> {
    let name = doc.rget(enc, key)?.as_name()?.to_string();
    if name == "Identity" {
        return Some(name);
    }
    let cf = doc.rget(enc, "CF")?.as_dict()?.clone();
    let entry = doc.rget(&cf, &name)?;
    Some(entry.as_dict()?.name("CFM").unwrap_or("").to_string())
}

fn read_sample(row: &[u8], index: usize, bpc: usize) -> u32 {
    match bpc {
        8 => *row.get(index).unwrap_or(&0) as u32,
        16 => {
            let i = index * 2;
            *row.get(i).unwrap_or(&0) as u32
        }
        1 | 2 | 4 => {
            let bit = index * bpc;
            let byte = *row.get(bit / 8).unwrap_or(&0);
            let shift = 8 - bpc - (bit % 8);
            ((byte >> shift) & ((1u8 << bpc) - 1)) as u32
        }
        _ => 0,
    }
}

#[derive(Clone, Debug)]
pub enum ColorSpace {
    Gray,
    Rgb,
    Cmyk,
    Indexed {
        table: Vec<[u8; 3]>,
    },
    /// A spot colour: one tint value pushed through `func` into `alternate`.
    Separation {
        alternate: Box<ColorSpace>,
        func: Option<Func>,
    },
    /// DeviceN: several tints, approximated with the first one.
    DeviceN {
        alternate: Box<ColorSpace>,
        func: Option<Func>,
    },
}

/// Tint transform of a Separation/DeviceN space (PDF function types 0 and 2).
#[derive(Clone, Debug)]
pub enum Func {
    Exp {
        c0: Vec<f32>,
        c1: Vec<f32>,
        n: f32,
    },
    Samples {
        dmin: f32,
        dmax: f32,
        size: usize,
        outs: usize,
        samples: Vec<f32>,
    },
}

impl Func {
    pub fn eval(&self, x: f32) -> Vec<f32> {
        match self {
            Func::Exp { c0, c1, n } => {
                let t = x.clamp(0.0, 1.0).powf(*n);
                c0.iter()
                    .zip(c1.iter())
                    .map(|(a, b)| a + t * (b - a))
                    .collect()
            }
            Func::Samples {
                dmin,
                dmax,
                size,
                outs,
                samples,
            } => {
                let span = (dmax - dmin).abs().max(1e-6);
                let t = ((x - dmin) / span).clamp(0.0, 1.0) * size.saturating_sub(1) as f32;
                let i0 = t.floor() as usize;
                let i1 = (i0 + 1).min(size.saturating_sub(1));
                let f = t - i0 as f32;
                (0..*outs)
                    .map(|c| {
                        let a = samples.get(i0 * outs + c).copied().unwrap_or(0.0);
                        let b = samples.get(i1 * outs + c).copied().unwrap_or(a);
                        a + f * (b - a)
                    })
                    .collect()
            }
        }
    }

    fn from_obj(doc: &Doc, obj: &Obj) -> Option<Func> {
        let stm = doc.resolve(obj).as_stream().cloned()?;
        let dict = stm.dict.clone();
        let range: Vec<f32> = dict
            .dget("Range")
            .and_then(|o| doc.resolve(o).as_array().map(|a| a.to_vec()))
            .map(|a| a.iter().filter_map(|o| o.as_num()).collect())
            .unwrap_or_default();
        let read_arr = |key: &str, fallback: f32| -> Vec<f32> {
            dict.dget(key)
                .and_then(|o| doc.resolve(o).as_array().map(|a| a.to_vec()))
                .map(|a| a.iter().filter_map(|o| o.as_num()).collect())
                .unwrap_or_else(|| vec![fallback])
        };
        match dict.int("FunctionType").unwrap_or(-1) {
            2 => {
                let mut c0 = read_arr("C0", 0.0);
                let mut c1 = read_arr("C1", 1.0);
                let n = dict.num("N").unwrap_or(1.0);
                let outs = c0.len().max(c1.len());
                c0.resize(outs, 0.0);
                c1.resize(outs, 1.0);
                for i in 0..outs {
                    let lo = range.get(i * 2).copied().unwrap_or(0.0);
                    let hi = range.get(i * 2 + 1).copied().unwrap_or(1.0);
                    let span = if (hi - lo).abs() < 1e-6 { 1.0 } else { hi - lo };
                    c0[i] = (c0[i] - lo) / span;
                    c1[i] = (c1[i] - lo) / span;
                }
                Some(Func::Exp { c0, c1, n })
            }
            0 => {
                let data = doc.decode_filters(&stm.dict, &stm.data).ok()?;
                // `/Size` is an array (one entry per input dimension) and
                // `/Outputs` is optional, defaulting to the /Range component count.
                let size = dict
                    .dget("Size")
                    .map(|o| match doc.resolve(o) {
                        Obj::Array(a) => a
                            .iter()
                            .map(|o| doc.resolve(o).as_int().unwrap_or(1).max(1) as usize)
                            .product::<usize>(),
                        other => other.as_int().unwrap_or(1).max(1) as usize,
                    })
                    .unwrap_or(1)
                    .max(1);
                let outs = dict
                    .int("Outputs")
                    .map(|v| v.max(0) as usize)
                    .filter(|v| *v > 0)
                    .unwrap_or_else(|| (range.len() / 2).max(1));
                let bits = dict.int("BitsPerSample").unwrap_or(8).clamp(1, 16) as usize;
                let domain = read_arr("Domain", 0.0);
                let dmin = domain.first().copied().unwrap_or(0.0);
                let dmax = domain.get(1).copied().unwrap_or(1.0);
                let decode: Vec<f32> = dict
                    .dget("Decode")
                    .and_then(|o| doc.resolve(o).as_array().map(|a| a.to_vec()))
                    .map(|a| a.iter().filter_map(|o| o.as_num()).collect())
                    .unwrap_or_default();
                let maxv = ((1u32 << bits) - 1) as f32;
                let mut samples = Vec::with_capacity(size * outs);
                let mut bit = 0usize;
                for _ in 0..size * outs {
                    let byte = bit / 8;
                    if byte >= data.len() {
                        break;
                    }
                    let v = if bits == 8 {
                        data[byte] as u32
                    } else {
                        read_sample(&data[byte..], 0, bits)
                    };
                    let mut v = v as f32 / maxv.max(1.0);
                    let i = samples.len() % outs;
                    if let (Some(a), Some(b)) =
                        (decode.get(i * 2).copied(), decode.get(i * 2 + 1).copied())
                    {
                        v = a + v * (b - a);
                    }
                    let lo = range.get(i * 2).copied().unwrap_or(0.0);
                    let hi = range.get(i * 2 + 1).copied().unwrap_or(1.0);
                    v = lo + v.clamp(0.0, 1.0) * (hi - lo);
                    samples.push(v);
                    bit += bits;
                }
                Some(Func::Samples {
                    dmin,
                    dmax,
                    size,
                    outs,
                    samples,
                })
            }
            // Type 4 (PostScript) is rare for spot colours; the alternate space
            // with a plain tint is a usable approximation.
            _ => None,
        }
    }
}

impl ColorSpace {
    pub fn components(&self) -> usize {
        match self {
            ColorSpace::Gray => 1,
            ColorSpace::Rgb => 3,
            ColorSpace::Cmyk => 4,
            ColorSpace::Indexed { .. } => 1,
            ColorSpace::Separation { .. } => 1,
            ColorSpace::DeviceN { .. } => 1,
        }
    }

    /// Convert this space's components (0..1) to an RGBA colour.
    pub fn to_rgba(&self, v: &[f32]) -> crate::raster::Rgba {
        let comp = |i: usize| v.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        match self {
            ColorSpace::Gray => {
                let g = (comp(0) * 255.0) as u8;
                [g, g, g, 255]
            }
            ColorSpace::Rgb => {
                let f = |x: f32| (x.clamp(0.0, 1.0) * 255.0) as u8;
                [f(comp(0)), f(comp(1)), f(comp(2)), 255]
            }
            ColorSpace::Cmyk => {
                let k = comp(3);
                let f = |x: f32| ((1.0 - x) * (1.0 - k) * 255.0) as u8;
                [f(comp(0)), f(comp(1)), f(comp(2)), 255]
            }
            ColorSpace::Indexed { table } => {
                let i = (comp(0) * 255.0).round() as usize;
                let e = table.get(i).copied().unwrap_or([0, 0, 0]);
                [e[0], e[1], e[2], 255]
            }
            ColorSpace::Separation { alternate, func }
            | ColorSpace::DeviceN { alternate, func } => {
                let mut comps = match func {
                    Some(f) => f.eval(comp(0)),
                    None => vec![comp(0)],
                };
                comps.resize(alternate.components(), 0.0);
                alternate.to_rgba(&comps)
            }
        }
    }

    pub fn from_obj(doc: &Doc, obj: &Option<Obj>) -> ColorSpace {
        let obj = match obj {
            Some(o) => o,
            None => return ColorSpace::Gray,
        };
        match obj {
            Obj::Name(n) => match n.as_str() {
                "DeviceGray" | "G" | "CalGray" => ColorSpace::Gray,
                "DeviceRGB" | "RGB" | "CalRGB" => ColorSpace::Rgb,
                "DeviceCMYK" | "CMYK" => ColorSpace::Cmyk,
                _ => ColorSpace::Gray,
            },
            Obj::Array(a) => {
                let head = a.first().and_then(|o| o.as_name()).unwrap_or("");
                match head {
                    "ICCBased" => {
                        // N from the ICC stream dict.
                        let n = a.get(1).and_then(|o| {
                            let res = doc.resolve(o);
                            res.as_dict().and_then(|d| d.int("N"))
                        });
                        match n {
                            Some(1) => ColorSpace::Gray,
                            Some(4) => ColorSpace::Cmyk,
                            _ => ColorSpace::Rgb,
                        }
                    }
                    "Indexed" | "I" => {
                        let base = ColorSpace::from_obj(doc, &a.get(1).cloned());
                        let table = match a.get(3).map(|o| doc.resolve(o)) {
                            Some(Obj::Stream(s)) => {
                                doc.decode_filters(&s.dict, &s.data).unwrap_or_default()
                            }
                            Some(Obj::Str(s)) => s,
                            _ => Vec::new(),
                        };
                        let palette: Vec<[u8; 3]> = table
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .map(|c| [c[0], c[1], c[2]])
                            .collect();
                        let _ = base;
                        ColorSpace::Indexed { table: palette }
                    }
                    "Separation" | "DeviceN" => {
                        // [/Separation /Name /AlternateSpace <function>]
                        let alternate = Box::new(ColorSpace::from_obj(doc, &a.get(2).cloned()));
                        let func = a.get(3).and_then(|o| Func::from_obj(doc, o));
                        if head == "DeviceN" {
                            ColorSpace::DeviceN { alternate, func }
                        } else {
                            ColorSpace::Separation { alternate, func }
                        }
                    }
                    "CalRGB" => ColorSpace::Rgb,
                    "Lab" => ColorSpace::Rgb,
                    _ => ColorSpace::Rgb,
                }
            }
            _ => ColorSpace::Gray,
        }
    }
}

// -- Filter helpers ---------------------------------------------------------

pub fn inflate(data: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut out = Vec::new();
    let mut d = flate2::read::ZlibDecoder::new(data);
    match d.read_to_end(&mut out) {
        Ok(_) => Ok(out),
        Err(_) => {
            // Some producers write raw deflate without the zlib wrapper.
            let mut raw = Vec::new();
            let mut d2 = flate2::read::DeflateDecoder::new(data);
            match d2.read_to_end(&mut raw) {
                Ok(_) => Ok(raw),
                Err(e) => Err(format!("flate error: {e}")),
            }
        }
    }
}

fn apply_predictor(data: Vec<u8>, parm: Option<&Obj>, resolve: &dyn Fn(&Obj) -> Obj) -> Vec<u8> {
    let dict = match parm {
        Some(p) => resolve(p).as_dict().cloned(),
        None => None,
    };
    let dict = match dict {
        Some(d) => d,
        None => return data,
    };
    let predictor = dict.int("Predictor").unwrap_or(1);
    if predictor <= 1 {
        return data;
    }
    let colors = dict.int("Colors").unwrap_or(1).max(1) as usize;
    let bpc = dict.int("BitsPerComponent").unwrap_or(8).max(1) as usize;
    let columns = dict.int("Columns").unwrap_or(1).max(1) as usize;
    let bpp = (colors * bpc).div_ceil(8);
    let row_len = (columns * colors * bpc).div_ceil(8);
    if predictor == 2 {
        if bpc != 8 {
            return data;
        }
        let mut out = data;
        for row in out.chunks_mut(row_len) {
            for i in bpp..row.len() {
                row[i] = row[i].wrapping_add(row[i - bpp]);
            }
        }
        return out;
    }
    // PNG predictors.
    let mut out = Vec::with_capacity(data.len());
    let mut prev = vec![0u8; row_len];
    let nrows = data.len() / (row_len + 1);
    for r in 0..nrows {
        let start = r * (row_len + 1);
        if start >= data.len() {
            break;
        }
        let filter = data[start];
        let row = &data[start + 1..(start + 1 + row_len).min(data.len())];
        let mut cur = vec![0u8; row_len];
        cur[..row.len()].copy_from_slice(row);
        for i in 0..row_len {
            let a = if i >= bpp { cur[i - bpp] } else { 0 };
            let b = prev[i];
            let c = if i >= bpp { prev[i - bpp] } else { 0 };
            let val = match filter {
                1 => cur[i].wrapping_add(a),
                2 => cur[i].wrapping_add(b),
                3 => cur[i].wrapping_add(((a as u16 + b as u16) / 2) as u8),
                4 => {
                    let p = a as i32 + b as i32 - c as i32;
                    let pa = (p - a as i32).abs();
                    let pb = (p - b as i32).abs();
                    let pc = (p - c as i32).abs();
                    let pr = if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    };
                    cur[i].wrapping_add(pr)
                }
                _ => cur[i],
            };
            cur[i] = val;
        }
        out.extend_from_slice(&cur);
        prev = cur;
    }
    out
}

fn read_field(data: &[u8], width: usize) -> u64 {
    let mut v = 0u64;
    for i in 0..width {
        v = (v << 8) | *data.get(i).unwrap_or(&0) as u64;
    }
    v
}

fn ascii_hex(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut hi: Option<u8> = None;
    for &c in data {
        if c == b'>' {
            break;
        }
        if let Some(v) = hex_val(c) {
            match hi {
                None => hi = Some(v),
                Some(h) => {
                    out.push(h * 16 + v);
                    hi = None;
                }
            }
        }
    }
    if let Some(h) = hi {
        out.push(h * 16);
    }
    out
}

fn ascii85(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut group: Vec<u8> = Vec::with_capacity(5);
    let mut i = 0;
    // Optional <~ prefix
    if data.len() >= 2 && data[0] == b'<' && data[1] == b'~' {
        i = 2;
    }
    while i < data.len() {
        let c = data[i];
        i += 1;
        if c == b'~' {
            break;
        }
        if c.is_ascii_whitespace() {
            continue;
        }
        if c == b'z' && group.is_empty() {
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&c) {
            continue;
        }
        group.push(c - b'!');
        if group.len() == 5 {
            let mut v: u64 = 0;
            for &g in &group {
                v = v * 85 + g as u64;
            }
            out.extend_from_slice(&[(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8]);
            group.clear();
        }
    }
    if group.len() > 1 {
        let n = group.len();
        while group.len() < 5 {
            group.push(84);
        }
        let mut v: u64 = 0;
        for &g in &group {
            v = v * 85 + g as u64;
        }
        let bytes = [(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8];
        out.extend_from_slice(&bytes[..n - 1]);
    }
    Ok(out)
}

fn run_length(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let len = data[i] as i32;
        i += 1;
        if len == 128 {
            break;
        }
        if len < 128 {
            let n = len as usize + 1;
            out.extend_from_slice(&data[i..(i + n).min(data.len())]);
            i += n;
        } else {
            if i < data.len() {
                let b = data[i];
                i += 1;
                for _ in 0..(257 - len as usize) {
                    out.push(b);
                }
            }
        }
    }
    out
}

fn lzw_decode(data: &[u8]) -> Result<Vec<u8>, String> {
    // Early change LZW as used by PDF.
    const CLEAR: u16 = 256;
    const EOD: u16 = 257;
    let mut table: Vec<Vec<u8>> = Vec::with_capacity(4096);
    let reset = |table: &mut Vec<Vec<u8>>| {
        table.clear();
        for i in 0..256u16 {
            table.push(vec![i as u8]);
        }
        table.push(Vec::new());
        table.push(Vec::new());
    };
    reset(&mut table);
    let mut out = Vec::new();
    let mut bitpos = 0usize;
    let mut width = 9u32;
    let mut prev: Option<u16> = None;
    loop {
        if bitpos + width as usize > data.len() * 8 {
            break;
        }
        let mut code = 0u32;
        for _ in 0..width {
            let byte = data[bitpos / 8];
            let bit = 7 - (bitpos % 8);
            code = (code << 1) | ((byte >> bit) & 1) as u32;
            bitpos += 1;
        }
        let code = code as u16;
        if code == CLEAR {
            reset(&mut table);
            width = 9;
            prev = None;
            continue;
        }
        if code == EOD {
            break;
        }
        let entry = if (code as usize) < table.len() {
            table[code as usize].clone()
        } else if let Some(p) = prev {
            let mut e = table[p as usize].clone();
            if let Some(first) = e.first().copied() {
                e.push(first);
            }
            e
        } else {
            return Err("corrupt LZW data".into());
        };
        out.extend_from_slice(&entry);
        if let Some(p) = prev {
            if table.len() < 4096 {
                let mut newe = table[p as usize].clone();
                if let Some(first) = entry.first().copied() {
                    newe.push(first);
                    table.push(newe);
                }
            }
        }
        prev = Some(code);
        let len = table.len();
        width = if len + 1 >= 2048 {
            12
        } else if len + 1 >= 1024 {
            11
        } else if len + 1 >= 512 {
            10
        } else {
            9
        };
    }
    Ok(out)
}

pub fn find(data: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || data.len() < needle.len() {
        return None;
    }
    let mut i = from;
    while i + needle.len() <= data.len() {
        if &data[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Parse "N G obj ... endobj" starting at `offset`.
pub fn parse_indirect(data: &[u8], offset: usize) -> Option<(Obj, usize)> {
    if offset >= data.len() {
        return None;
    }
    let mut lx = Lexer::new(data, offset);
    lx.skip_ws();
    let _num = lx.parse_number();
    lx.skip_ws();
    let _gen = lx.parse_number();
    lx.skip_ws();
    if !lx.starts_with(b"obj") {
        return None;
    }
    lx.pos += 3;
    let (value, mut pos) = parse_obj(data, lx.pos, 0)?;
    let mut dict = match value {
        Obj::Dict(d) => d,
        other => return Some((other, pos)),
    };
    let mut probe = Lexer::new(data, pos);
    probe.skip_ws();
    if !probe.starts_with(b"stream") {
        return Some((Obj::Dict(dict), pos));
    }
    pos = probe.pos + 6;
    // Skip EOL after "stream".
    if data.get(pos) == Some(&b'\r') {
        pos += 1;
    }
    if data.get(pos) == Some(&b'\n') {
        pos += 1;
    }
    let start = pos;
    let len_obj = dict.dget("Length").cloned();
    let declared = match &len_obj {
        Some(Obj::Int(i)) if *i >= 0 => Some(*i as usize),
        _ => None,
    };
    let mut end = None;
    if let Some(len) = declared {
        if start + len <= data.len() {
            let after = start + len;
            let mut check = Lexer::new(data, after);
            check.skip_ws();
            if check.starts_with(b"endstream") {
                end = Some(after);
            }
        }
    }
    let end = match end {
        Some(e) => e,
        None => find(data, b"endstream", start).unwrap_or(data.len().min(start + 1)),
    };
    let raw = data[start..end.min(data.len())].to_vec();
    dict.insert("Length".into(), Obj::Int(raw.len() as i64));
    let stm = Arc::new(Stream { dict, data: raw });
    Some((Obj::Stream(stm), end))
}
