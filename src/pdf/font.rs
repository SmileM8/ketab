//! PDF fonts.
//!
//! Embedded TrueType/CFF fonts are rendered from their real outlines, so text
//! stays crisp when zoomed in. Fonts that are not embedded fall back to a
//! matching system font (or the built-in one) with PDF widths preserved.

use super::parse::{parse_obj, Dict, DictExt, Doc, Lexer, Obj};
use crate::raster::{Affine, Path, Pt};
use ab_glyph::{Font, FontArc, GlyphId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub struct FontData {
    pub face: FontArc,
    pub upem: f32,
    pub two_byte: bool,
    /// CID -> glyph id, when the font provides an explicit map.
    pub cid_map: Option<Vec<u16>>,
    pub first_code: u32,
    pub widths: Vec<f32>,
    pub default_width: f32,
    pub encoding: Vec<Option<char>>,
    /// Code -> character from `/ToUnicode`.
    pub unicode: HashMap<u32, char>,
    /// Full text of `/ToUnicode` entries that expand to more than one
    /// character (ligatures such as `fi`, multi-codepoint sequences).
    pub unicode_multi: HashMap<u32, Box<str>>,
    /// Type0 fonts whose CMap names Unicode code units directly
    /// (UCS-2 / UTF-16 encodings): with no `/ToUnicode` present the character
    /// code itself is the Unicode value.
    pub ucs2: bool,
    pub embedded: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    Sans,
    Serif,
    Mono,
}

impl FontData {
    pub fn load(doc: &Doc, dict: &Dict) -> Arc<FontData> {
        let base = dict.name("BaseFont").unwrap_or("").to_string();
        let clean = clean_name(&base);
        let subtype = dict.name("Subtype").unwrap_or("");
        let is_type0 = subtype == "Type0";

        let mut face: Option<FontArc> = None;
        let mut widths: Vec<f32> = Vec::new();
        let mut first_code = 0u32;
        let mut default_width = 0.0f32;
        let mut cid_map = None;
        let mut two_byte = false;
        let mut ucs2 = false;

        if is_type0 {
            two_byte = true;
            default_width = 1000.0;
            let enc = doc.rget(dict, "Encoding");
            let enc_name = match &enc {
                Some(Obj::Name(n)) => n.clone(),
                Some(o) => o
                    .as_dict()
                    .and_then(|d| d.name("CMapName"))
                    .unwrap_or("")
                    .to_string(),
                None => String::new(),
            };
            if enc_name.contains("UCS2") || enc_name.contains("UTF16") {
                two_byte = true;
            }
            ucs2 = enc_name.contains("UCS2")
                || enc_name.contains("UTF16")
                || enc_name.contains("UCS-2")
                || enc_name.contains("UTF-16");
            if let Some(descs) = dict
                .dget("DescendantFonts")
                .and_then(|o| doc.resolve(o).as_array().map(|a| a.to_vec()))
            {
                if let Some(first) = descs.first() {
                    let d = doc.resolve(first);
                    if let Some(dd) = d.as_dict() {
                        default_width = dd.num("DW").unwrap_or(1000.0);
                        if let Some(w) = doc
                            .rget(dd, "W")
                            .and_then(|o| o.as_array().map(|a| a.to_vec()))
                        {
                            widths = parse_cid_widths(doc, &w);
                            first_code = 0;
                        }
                        if let Some(fd) = doc.rget(dd, "FontDescriptor") {
                            if let Some(fdd) = fd.as_dict() {
                                face = embedded_face(doc, fdd);
                            }
                        }
                        if let Some(Obj::Stream(s)) = doc.rget(dd, "CIDToGIDMap") {
                            if let Ok(data) = doc.decode_filters(&s.dict, &s.data) {
                                let v: Vec<u16> = data
                                    .as_chunks::<2>()
                                    .0
                                    .iter()
                                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                                    .collect();
                                cid_map = Some(v);
                            }
                        }
                    }
                }
            }
        } else {
            // Simple font.
            if let Some(fd) = doc.rget(dict, "FontDescriptor") {
                if let Some(fdd) = fd.as_dict() {
                    face = embedded_face(doc, fdd);
                    let missing = fdd.num("MissingWidth").unwrap_or(0.0);
                    if missing > 0.0 {
                        default_width = missing;
                    }
                }
            }
            first_code = dict.int("FirstChar").unwrap_or(0).max(0) as u32;
            if let Some(w) = doc
                .rget(dict, "Widths")
                .and_then(|o| o.as_array().map(|a| a.to_vec()))
            {
                widths = w
                    .iter()
                    .map(|o| doc.resolve(o).as_num().unwrap_or(0.0))
                    .collect();
            }
            if default_width <= 0.0 {
                default_width = 500.0;
            }
        }

        let family = family_of(&clean);
        let bold = clean.to_lowercase().contains("bold")
            || clean.to_lowercase().contains("black")
            || clean.to_lowercase().contains("heavy");
        let italic =
            clean.to_lowercase().contains("italic") || clean.to_lowercase().contains("oblique");
        let embedded = face.is_some();
        let face = face.unwrap_or_else(|| fallback(family, bold, italic));
        let upem = face.units_per_em().unwrap_or(1000.0).max(1.0);

        let encoding = if two_byte {
            vec![None; 256]
        } else {
            build_encoding(doc, dict)
        };
        // `/ToUnicode` is the most reliable code -> character map a PDF carries:
        // subset CFF/Type1 fonts often use symbolic codes that glyph names
        // describe poorly or not at all, and a missing name used to drop the
        // whole run of text. Prefer it over the glyph-name table.
        let maps = build_unicode_map(doc, dict);
        let unicode = maps.first;
        let unicode_multi = maps.multi;

        Arc::new(FontData {
            face,
            upem,
            two_byte,
            cid_map,
            first_code,
            widths,
            default_width: if default_width > 0.0 {
                default_width
            } else {
                500.0
            },
            encoding,
            embedded,
            unicode,
            unicode_multi,
            ucs2,
        })
    }

    /// Unicode character for a character code used by a text-show operator.
    ///
    /// `/ToUnicode` is authoritative when present; otherwise simple fonts use
    /// their encoding table (Standard/WinAnsi/MacRoman plus `/Differences`)
    /// and Type0 fonts with a UCS-2/UTF-16 CMap map the code directly. Two-byte
    /// CID codes with neither are reported as unmapped rather than guessed.
    pub fn to_unicode(&self, code: u32) -> Option<char> {
        if let Some(ch) = self.unicode.get(&code) {
            return Some(*ch);
        }
        if self.two_byte {
            if self.ucs2 {
                return char::from_u32(code);
            }
            return None;
        }
        self.encoding.get(code as usize).copied().flatten()
    }

    /// Append the Unicode text for a character code to `out`. Returns `false`
    /// when the code has no mapping; callers should skip it and keep going.
    pub fn push_unicode(&self, code: u32, out: &mut String) -> bool {
        if let Some(text) = self.unicode_multi.get(&code) {
            out.push_str(text);
            return true;
        }
        match self.to_unicode(code) {
            Some(ch) => {
                out.push(ch);
                true
            }
            None => false,
        }
    }

    fn code_to_gid(&self, code: u32) -> Option<GlyphId> {
        let by_unicode = || {
            let ch = *self.unicode.get(&code)?;
            let g = self.face.glyph_id(ch);
            if g.0 != 0 {
                Some(g)
            } else {
                None
            }
        };
        if self.two_byte {
            let cid = code as u16;
            let gid = match &self.cid_map {
                Some(m) => *m.get(cid as usize).unwrap_or(&0),
                None => cid,
            };
            // An embedded subset is laid out in glyph order, so the CID already
            // names the right outline — including the shaped Arabic/Persian
            // presentation forms. `ToUnicode` there maps to the plain letter and
            // would look up the unshaped form in the substitute face, so it is
            // only used when the glyph order is not available to us.
            if self.embedded && gid != 0 && (gid as usize) < self.face.glyph_count() {
                return Some(GlyphId(gid));
            }
            if let Some(g) = by_unicode() {
                return Some(g);
            }
            return Some(GlyphId(gid));
        }
        let idx = code as usize;
        if let Some(Some(ch)) = self.encoding.get(idx) {
            let g = self.face.glyph_id(*ch);
            if g.0 != 0 {
                return Some(g);
            }
        }
        if self.embedded && (code as usize) < self.face.glyph_count().min(u16::MAX as usize) {
            // Symbol fonts and odd encodings frequently map one to one.
            return Some(GlyphId(code as u16));
        }
        by_unicode()
    }

    /// Advance width in glyph space units (1/1000 em).
    pub fn advance(&self, code: u32) -> f32 {
        let idx = code.wrapping_sub(self.first_code) as usize;
        if let Some(w) = self.widths.get(idx) {
            if *w > 0.0 {
                return *w;
            }
        }
        if let Some(gid) = self.code_to_gid(code) {
            let adv = self.face.h_advance_unscaled(gid) / self.upem * 1000.0;
            if adv > 0.0 {
                return adv;
            }
        }
        self.default_width
    }

    /// Build the filled outline for a code, mapped by `m` (font units -> page).
    pub fn glyph_path(&self, code: u32, m: &Affine) -> Option<Path> {
        let gid = self.code_to_gid(code)?;
        let outline = self.face.outline(gid)?;
        let mut path = Path::default();
        if outline.curves.is_empty() {
            return None;
        }
        let tp = |p: ab_glyph::Point| m.apply(Pt::new(p.x, p.y));
        let mut cur: Option<Pt> = None;
        for curve in &outline.curves {
            match *curve {
                ab_glyph::OutlineCurve::Line(a, b) => {
                    let pa = tp(a);
                    if cur
                        .map(|c| (c.x - pa.x).abs() > 1e-4 || (c.y - pa.y).abs() > 1e-4)
                        .unwrap_or(true)
                    {
                        path.move_to(pa.x, pa.y);
                    }
                    let pb = tp(b);
                    path.line_to(pb.x, pb.y);
                    cur = Some(pb);
                }
                ab_glyph::OutlineCurve::Quad(a, c, b) => {
                    let pa = tp(a);
                    if cur
                        .map(|p| (p.x - pa.x).abs() > 1e-4 || (p.y - pa.y).abs() > 1e-4)
                        .unwrap_or(true)
                    {
                        path.move_to(pa.x, pa.y);
                    }
                    let pc = tp(c);
                    let pb = tp(b);
                    path.quad_to(pc.x, pc.y, pb.x, pb.y);
                    cur = Some(pb);
                }
                ab_glyph::OutlineCurve::Cubic(a, c1, c2, b) => {
                    let pa = tp(a);
                    if cur
                        .map(|p| (p.x - pa.x).abs() > 1e-4 || (p.y - pa.y).abs() > 1e-4)
                        .unwrap_or(true)
                    {
                        path.move_to(pa.x, pa.y);
                    }
                    let p1 = tp(c1);
                    let p2 = tp(c2);
                    let pb = tp(b);
                    path.cubic_to(p1.x, p1.y, p2.x, p2.y, pb.x, pb.y);
                    cur = Some(pb);
                }
            }
        }
        path.close();
        Some(path)
    }
}

fn parse_cid_widths(doc: &Doc, arr: &[Obj]) -> Vec<f32> {
    let mut widths = vec![0f32; 65536];
    let mut i = 0usize;
    while i < arr.len() {
        let first = doc.resolve(&arr[i]).as_int().unwrap_or(0).max(0) as usize;
        i += 1;
        if i >= arr.len() {
            break;
        }
        match doc.resolve(&arr[i]) {
            Obj::Array(list) => {
                for (k, o) in list.iter().enumerate() {
                    let w = doc.resolve(o).as_num().unwrap_or(0.0);
                    if let Some(slot) = widths.get_mut(first + k) {
                        *slot = w;
                    }
                }
                i += 1;
            }
            other => {
                let last = other.as_int().unwrap_or(first as i64).max(0) as usize;
                i += 1;
                let w = arr
                    .get(i)
                    .map(|o| doc.resolve(o).as_num().unwrap_or(0.0))
                    .unwrap_or(0.0);
                i += 1;
                let end = last.min(65535);
                if first <= end {
                    widths[first..=end].fill(w);
                }
            }
        }
    }
    widths
}

fn embedded_face(doc: &Doc, fd: &Dict) -> Option<FontArc> {
    for key in ["FontFile2", "FontFile3", "FontFile"] {
        if let Some(Obj::Stream(s)) = doc.rget(fd, key) {
            let sf = s.dict.name("Subtype").unwrap_or("");
            // A bare Type 1 program still needs eexec decryption, which is not
            // implemented; the substitute font covers those files.
            if key == "FontFile" {
                continue;
            }
            let data = if key == "FontFile3" {
                doc.decode_filters(&s.dict, &s.data).ok()?
            } else {
                match doc.decode_filters(&s.dict, &s.data) {
                    Ok(d) => d,
                    Err(_) => s.data.clone(),
                }
            };
            // Type1C / CIDFontType0C are naked CFF programs: wrap them in an
            // OpenType container so the real outlines can be rendered.
            if key == "FontFile3" && (sf == "Type1C" || sf == "CIDFontType0C") {
                if let Some(font) =
                    super::cff::wrap(&data).and_then(|t| FontArc::try_from_vec(t).ok())
                {
                    return Some(font);
                }
                continue;
            }
            if let Ok(f) = FontArc::try_from_vec(data) {
                return Some(f);
            }
        }
    }
    None
}

fn clean_name(base: &str) -> String {
    // Strip subset prefix "ABCDEF+".
    let mut s = base.to_string();
    if s.len() > 7 {
        let bytes = s.as_bytes();
        if bytes[6] == b'+' && bytes[..6].iter().all(|c| c.is_ascii_uppercase()) {
            s = s[7..].to_string();
        }
    }
    s
}

fn family_of(name: &str) -> Family {
    let n = name.to_lowercase();
    if n.contains("courier") || n.contains("mono") || n.contains("consol") {
        Family::Mono
    } else if n.contains("times")
        || n.contains("serif")
        || n.contains("georgia")
        || n.contains("garamond")
        || n.contains("book")
    {
        Family::Serif
    } else {
        Family::Sans
    }
}

fn build_encoding(doc: &Doc, dict: &Dict) -> Vec<Option<char>> {
    let mut table: Vec<Option<char>> = (0u8..=255u8)
        .map(|c| {
            if (32..127).contains(&c) {
                Some(c as char)
            } else {
                None
            }
        })
        .collect();
    let mut base = String::from("StandardEncoding");
    let enc = doc.rget(dict, "Encoding");
    let mut diffs: Vec<Obj> = Vec::new();
    match &enc {
        Some(Obj::Name(n)) => base = n.clone(),
        Some(o) => {
            if let Some(d) = o.as_dict() {
                if let Some(b) = d.name("BaseEncoding") {
                    base = b.to_string();
                }
                if let Some(list) = d.arr("Differences") {
                    diffs = list.to_vec();
                }
            }
        }
        None => {}
    }
    match base.as_str() {
        "WinAnsiEncoding" => {
            for c in 128u8..=255 {
                table[c as usize] = win_ansi(c);
            }
        }
        "MacRomanEncoding" => {
            for c in 128u8..=255 {
                table[c as usize] = win_ansi(c);
            }
        }
        _ => {
            // StandardEncoding: mostly ASCII, with a few extras.
            for c in 128u8..=255 {
                table[c as usize] = None;
            }
            table[0x27] = Some('\u{2019}');
            table[0x60] = Some('\u{2018}');
            table[0xA4] = Some('\u{2044}');
            table[0xAB] = Some('\u{2014}');
            table[0xB1] = Some('\u{2013}');
            table[0xD0] = Some('\u{2014}');
        }
    }
    // Explicit differences.
    let mut code = 0usize;
    for item in diffs {
        match doc.resolve(&item) {
            Obj::Int(i) => code = i.max(0) as usize,
            Obj::Name(n) => {
                if let Some(c) = glyph_name_to_char(&n) {
                    if code < 256 {
                        table[code] = Some(c);
                    }
                }
                code += 1;
            }
            _ => {}
        }
    }
    table
}

/// `/ToUnicode` tables: first character per code (used for glyph lookup) and
/// the full expansion for codes that map to several characters.
#[derive(Default)]
struct UnicodeMaps {
    first: HashMap<u32, char>,
    multi: HashMap<u32, Box<str>>,
}

impl UnicodeMaps {
    fn insert(&mut self, code: u32, text: String) {
        let mut chars = text.chars();
        let Some(first) = chars.next() else { return };
        self.first.insert(code, first);
        if chars.next().is_some() {
            self.multi.insert(code, text.into_boxed_str());
        } else {
            self.multi.remove(&code);
        }
    }

    fn insert_char(&mut self, code: u32, ch: char) {
        self.first.insert(code, ch);
        self.multi.remove(&code);
    }
}

/// Parse a `/ToUnicode` CMap into code -> text tables.
///
/// Handles the `bfchar` and `bfrange` sections, which is everything producers
/// emit in practice. Anything unreadable is simply left out of the map, so a
/// broken CMap degrades to the glyph-name encoding instead of failing.
fn build_unicode_map(doc: &Doc, dict: &Dict) -> UnicodeMaps {
    let mut maps = UnicodeMaps::default();
    let stm = match doc
        .rget(dict, "ToUnicode")
        .and_then(|o| o.as_stream().cloned())
    {
        Some(s) => s,
        None => return maps,
    };
    let data = match doc.decode_filters(&stm.dict, &stm.data) {
        Ok(d) => d,
        Err(_) => return maps,
    };
    let mut mode = 0u8;
    let mut pending: Vec<Obj> = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let mut lx = Lexer::new(&data, pos);
        lx.skip_ws();
        pos = lx.pos;
        if pos >= data.len() {
            break;
        }
        let c = data[pos];
        let starts_value = c == b'<'
            || c == b'['
            || c == b'('
            || c == b'/'
            || c == b'+'
            || c == b'-'
            || c == b'.'
            || c.is_ascii_digit();
        if starts_value {
            match parse_obj(&data, pos, 0) {
                Some((o, np)) if np > pos => {
                    if mode != 0 {
                        // Defensive cap: a malformed CMap without an end
                        // keyword must not grow this list without bound.
                        if pending.len() < 200_000 {
                            pending.push(o);
                        }
                    }
                    pos = np;
                }
                _ => pos += 1,
            }
            continue;
        }
        if c.is_ascii_alphabetic() {
            let start = pos;
            while pos < data.len() && (data[pos].is_ascii_alphanumeric() || data[pos] == b'*') {
                pos += 1;
            }
            match &data[start..pos] {
                b"beginbfchar" => {
                    mode = 1;
                    pending.clear();
                }
                b"beginbfrange" => {
                    mode = 2;
                    pending.clear();
                }
                b"endbfchar" => {
                    bf_chars(&pending, &mut maps);
                    mode = 0;
                    pending.clear();
                }
                b"endbfrange" => {
                    bf_ranges(&pending, &mut maps);
                    mode = 0;
                    pending.clear();
                }
                _ => {}
            }
            continue;
        }
        pos += 1;
    }
    maps
}

fn cmap_code(o: &Obj) -> Option<u32> {
    let b = o.as_bytes()?;
    if b.is_empty() || b.len() > 4 {
        return None;
    }
    Some(b.iter().fold(0u32, |acc, &x| (acc << 8) | x as u32))
}

/// Decode a CMap destination: UTF-16BE (surrogate pairs and multi-character
/// expansions included) or a single-byte code as one character.
fn cmap_text(o: &Obj) -> Option<String> {
    let b = o.as_bytes()?;
    if b.is_empty() {
        return None;
    }
    let mut out = String::new();
    if b.len() == 1 {
        out.push(b[0] as char);
    } else {
        let units = b.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]));
        for r in char::decode_utf16(units) {
            out.push(r.unwrap_or('\u{FFFD}'));
        }
    }
    // U+0000 is the conventional "undefined" entry; never treat it as text.
    if out.is_empty() || out.starts_with('\0') {
        return None;
    }
    Some(out)
}

fn bf_chars(pending: &[Obj], maps: &mut UnicodeMaps) {
    for pair in pending.as_chunks::<2>().0 {
        if let (Some(code), Some(text)) = (cmap_code(&pair[0]), cmap_text(&pair[1])) {
            maps.insert(code, text);
        }
    }
}

fn bf_ranges(pending: &[Obj], maps: &mut UnicodeMaps) {
    for triple in pending.as_chunks::<3>().0 {
        let (lo, hi) = match (cmap_code(&triple[0]), cmap_code(&triple[1])) {
            (Some(a), Some(b)) => (a, b),
            _ => continue,
        };
        if hi < lo || hi - lo > 0xFFFF {
            continue;
        }
        if let Some(list) = triple[2].as_array() {
            for (k, o) in list.iter().enumerate() {
                if let Some(text) = cmap_text(o) {
                    maps.insert(lo.saturating_add(k as u32), text);
                }
            }
            continue;
        }
        let base = match triple[2].as_bytes().and_then(|b| b.get(0..2)) {
            Some(b) => u16::from_be_bytes([b[0], b[1]]) as u32,
            None => continue,
        };
        for code in lo..=hi {
            let v = base + (code - lo);
            if v > 0xFFFF {
                break;
            }
            if let Some(ch) = char::from_u32(v) {
                if ch != '\0' {
                    maps.insert_char(code, ch);
                }
            }
        }
    }
}

fn win_ansi(c: u8) -> Option<char> {
    let ch = match c {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        0xA0..=0xFF => c as char,
        _ => return None,
    };
    Some(ch)
}

/// Glyph names that show up in /Differences arrays.
pub(crate) fn glyph_name_to_char(name: &str) -> Option<char> {
    let n = name.split('.').next().unwrap_or(name);
    if n.len() == 1 {
        return n.chars().next();
    }
    if let Some(rest) = n.strip_prefix("uni") {
        if rest.len() >= 4 {
            return u32::from_str_radix(&rest[..4], 16)
                .ok()
                .and_then(char::from_u32);
        }
    }
    if let Some(rest) = n.strip_prefix('u') {
        if rest.len() >= 4 && rest.len() <= 6 {
            return u32::from_str_radix(rest, 16).ok().and_then(char::from_u32);
        }
    }
    // Some producers write ligature names with underscores (`f_f`, `f_f_i`)
    // even though the standard names are `ff` and `ffi`. Fold them so the
    // glyph is found instead of leaving a hole in the word.
    if n.contains('_') {
        return glyph_name_to_char(&n.replace('_', ""));
    }
    if let Some(c) = accented_latin(n) {
        return Some(c);
    }
    let ch = match n {
        "space" => ' ',
        "exclam" => '!',
        "quotedbl" => '"',
        "numbersign" => '#',
        "dollar" => '$',
        "percent" => '%',
        "ampersand" => '&',
        "quotesingle" | "quoteright" => '\u{2019}',
        "quoteleft" => '\u{2018}',
        "parenleft" => '(',
        "parenright" => ')',
        "asterisk" => '*',
        "plus" => '+',
        "comma" => ',',
        "hyphen" | "minus" => '-',
        "period" => '.',
        "slash" => '/',
        "zero" => '0',
        "one" => '1',
        "two" => '2',
        "three" => '3',
        "four" => '4',
        "five" => '5',
        "six" => '6',
        "seven" => '7',
        "eight" => '8',
        "nine" => '9',
        "colon" => ':',
        "semicolon" => ';',
        "less" => '<',
        "equal" => '=',
        "greater" => '>',
        "question" => '?',
        "at" => '@',
        "bracketleft" => '[',
        "backslash" => '\\',
        "bracketright" => ']',
        "asciicircum" => '^',
        "underscore" => '_',
        "grave" => '`',
        "braceleft" => '{',
        "bar" => '|',
        "braceright" => '}',
        "asciitilde" => '~',
        "bullet" => '\u{2022}',
        "endash" => '\u{2013}',
        "emdash" => '\u{2014}',
        "quotedblleft" => '\u{201C}',
        "quotedblright" => '\u{201D}',
        "ellipsis" => '\u{2026}',
        "quotesinglbase" => '\u{201A}',
        "quotedblbase" => '\u{201E}',
        "dagger" => '\u{2020}',
        "daggerdbl" => '\u{2021}',
        "perthousand" => '\u{2030}',
        "fi" => '\u{FB01}',
        "fl" => '\u{FB02}',
        "ff" => '\u{FB00}',
        "ffi" => '\u{FB03}',
        "ffl" => '\u{FB04}',
        "germandbls" => '\u{00DF}',
        "ae" => '\u{00E6}',
        "AE" => '\u{00C6}',
        "oe" => '\u{0153}',
        "OE" => '\u{0152}',
        "oslash" => '\u{00F8}',
        "Oslash" => '\u{00D8}',
        "dotlessi" => '\u{0131}',
        "Euro" => '\u{20AC}',
        "copyright" => '\u{00A9}',
        "registered" => '\u{00AE}',
        "trademark" => '\u{2122}',
        "degree" => '\u{00B0}',
        "plusminus" => '\u{00B1}',
        "multiply" => '\u{00D7}',
        "divide" => '\u{00F7}',
        "nbspace" => '\u{00A0}',
        _ => return None,
    };
    Some(ch)
}

/// Accented Latin letters, which is where most real documents break: a
/// `/Differences` array names them `udieresis`, `eacute`, `gbreve`, and a
/// missing entry used to render as nothing at all.
fn accented_latin(n: &str) -> Option<char> {
    Some(match n {
        "Agrave" => 'À',
        "Aacute" => 'Á',
        "Acircumflex" => 'Â',
        "Atilde" => 'Ã',
        "Adieresis" => 'Ä',
        "Aring" => 'Å',
        "AE" => 'Æ',
        "Ccedilla" => 'Ç',
        "Egrave" => 'È',
        "Eacute" => 'É',
        "Ecircumflex" => 'Ê',
        "Edieresis" => 'Ë',
        "Igrave" => 'Ì',
        "Iacute" => 'Í',
        "Icircumflex" => 'Î',
        "Idieresis" => 'Ï',
        "Ntilde" => 'Ñ',
        "Ograve" => 'Ò',
        "Oacute" => 'Ó',
        "Ocircumflex" => 'Ô',
        "Otilde" => 'Õ',
        "Odieresis" => 'Ö',
        "Oslash" => 'Ø',
        "Ugrave" => 'Ù',
        "Uacute" => 'Ú',
        "Ucircumflex" => 'Û',
        "Udieresis" => 'Ü',
        "Yacute" => 'Ý',
        "Thorn" => 'Þ',
        "agrave" => 'à',
        "aacute" => 'á',
        "acircumflex" => 'â',
        "atilde" => 'ã',
        "adieresis" => 'ä',
        "aring" => 'å',
        "ae" => 'æ',
        "ccedilla" => 'ç',
        "egrave" => 'è',
        "eacute" => 'é',
        "ecircumflex" => 'ê',
        "edieresis" => 'ë',
        "igrave" => 'ì',
        "iacute" => 'í',
        "icircumflex" => 'î',
        "idieresis" => 'ï',
        "eth" => 'ð',
        "ntilde" => 'ñ',
        "ograve" => 'ò',
        "oacute" => 'ó',
        "ocircumflex" => 'ô',
        "otilde" => 'õ',
        "odieresis" => 'ö',
        "oslash" => 'ø',
        "ugrave" => 'ù',
        "uacute" => 'ú',
        "ucircumflex" => 'û',
        "udieresis" => 'ü',
        "yacute" => 'ý',
        "thorn" => 'þ',
        "ydieresis" => 'ÿ',
        "Amacron" => 'Ā',
        "amacron" => 'ā',
        "Abreve" => 'Ă',
        "abreve" => 'ă',
        "Aogonek" => 'Ą',
        "aogonek" => 'ą',
        "Cacute" => 'Ć',
        "cacute" => 'ć',
        "Ccaron" => 'Č',
        "ccaron" => 'č',
        "Dcaron" => 'Ď',
        "dcaron" => 'ď',
        "Dcroat" => 'Đ',
        "dcroat" => 'đ',
        "Emacron" => 'Ē',
        "emacron" => 'ē',
        "Eogonek" => 'Ę',
        "eogonek" => 'ę',
        "Ecaron" => 'Ě',
        "ecaron" => 'ě',
        "Gbreve" => 'Ğ',
        "gbreve" => 'ğ',
        "Gcommaaccent" => 'Ģ',
        "gcommaaccent" => 'ģ',
        "Idotaccent" => 'İ',
        "Imacron" => 'Ī',
        "imacron" => 'ī',
        "Iogonek" => 'Į',
        "iogonek" => 'į',
        "Kcommaaccent" => 'Ķ',
        "kcommaaccent" => 'ķ',
        "Lacute" => 'Ĺ',
        "lacute" => 'ĺ',
        "Lcaron" => 'Ľ',
        "lcaron" => 'ľ',
        "Lcommaaccent" => 'Ļ',
        "lcommaaccent" => 'ļ',
        "Lslash" => 'Ł',
        "lslash" => 'ł',
        "Nacute" => 'Ń',
        "nacute" => 'ń',
        "Ncaron" => 'Ň',
        "ncaron" => 'ň',
        "Ncommaaccent" => 'Ņ',
        "ncommaaccent" => 'ņ',
        "Omacron" => 'Ō',
        "omacron" => 'ō',
        "Ohungarumlaut" => 'Ő',
        "ohungarumlaut" => 'ő',
        "Racute" => 'Ŕ',
        "racute" => 'ŕ',
        "Rcaron" => 'Ř',
        "rcaron" => 'ř',
        "Rcommaaccent" => 'Ŗ',
        "rcommaaccent" => 'ŗ',
        "Sacute" => 'Ś',
        "sacute" => 'ś',
        "Scaron" => 'Š',
        "scaron" => 'š',
        "Scedilla" => 'Ş',
        "scedilla" => 'ş',
        "Scommaaccent" => 'Ș',
        "scommaaccent" => 'ș',
        "Tcaron" => 'Ť',
        "tcaron" => 'ť',
        "Tcommaaccent" => 'Ţ',
        "tcommaaccent" => 'ţ',
        "Umacron" => 'Ū',
        "umacron" => 'ū',
        "Uring" => 'Ů',
        "uring" => 'ů',
        "Uhungarumlaut" => 'Ű',
        "uhungarumlaut" => 'ű',
        "Uogonek" => 'Ų',
        "uogonek" => 'ų',
        "Ydieresis" => 'Ÿ',
        "Zacute" => 'Ź',
        "zacute" => 'ź',
        "Zcaron" => 'Ž',
        "zcaron" => 'ž',
        "Zdotaccent" => 'Ż',
        "zdotaccent" => 'ż',
        _ => return None,
    })
}

// -- Fallback fonts ---------------------------------------------------------

/// Family index, bold, italic -> loaded face.
type FallbackKey = (u8, bool, bool);
static CACHE: OnceLock<Mutex<HashMap<FallbackKey, FontArc>>> = OnceLock::new();

/// A usable fallback face. Windows system fonts give the best fidelity for the
/// standard PDF fonts; the built-in font guarantees the viewer always works.
pub fn fallback(family: Family, bold: bool, italic: bool) -> FontArc {
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (
        match family {
            Family::Sans => 0u8,
            Family::Serif => 1,
            Family::Mono => 2,
        },
        bold,
        italic,
    );
    if let Ok(mut guard) = cache.lock() {
        if let Some(f) = guard.get(&key) {
            return f.clone();
        }
        if let Some(f) = load_system(family, bold, italic) {
            guard.insert(key, f.clone());
            return f;
        }
        let ubuntu =
            FontArc::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).expect("built-in font");
        guard.insert(key, ubuntu.clone());
        return ubuntu;
    }
    FontArc::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).expect("built-in font")
}

#[cfg(windows)]
pub fn system_font_source(family: Family, bold: bool, italic: bool) -> Option<Vec<u8>> {
    let base = match family {
        Family::Sans => "arial",
        Family::Serif => "times",
        Family::Mono => "cour",
    };
    let suffix = match (bold, italic) {
        (false, false) => "",
        (true, false) => "bd",
        (false, true) => "i",
        (true, true) => "bi",
    };
    let candidates = [
        format!("C:/Windows/Fonts/{base}{suffix}.ttf"),
        format!("C:/Windows/Fonts/{base}.ttf"),
        format!(
            "C:/Windows/Fonts/segoeui{}.ttf",
            if bold { "b" } else { "" }
        ),
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(&path) {
            if FontArc::try_from_vec(bytes.clone()).is_ok() {
                return Some(bytes);
            }
        }
    }
    None
}

#[cfg(not(windows))]
pub fn system_font_source(_family: Family, _bold: bool, _italic: bool) -> Option<Vec<u8>> {
    None
}

/// Raw bytes of the font program that [`fallback`] selects for this family and
/// role (the system font when available, otherwise the built-in replacement).
/// The EPUB shaping engine uses these so `rustybuzz` shapes glyphs from the
/// exact same program whose outlines are drawn.
pub fn fallback_source(family: Family, bold: bool, italic: bool) -> Vec<u8> {
    system_font_source(family, bold, italic)
        .unwrap_or_else(|| epaint_default_fonts::UBUNTU_LIGHT.to_vec())
}

#[cfg(windows)]
fn load_system(family: Family, bold: bool, italic: bool) -> Option<FontArc> {
    FontArc::try_from_vec(system_font_source(family, bold, italic)?).ok()
}

#[cfg(not(windows))]
fn load_system(_family: Family, _bold: bool, _italic: bool) -> Option<FontArc> {
    None
}

/// Expose a broader lookup for text export.
pub fn face_for_family(family: Family, bold: bool, italic: bool) -> FontArc {
    fallback(family, bold, italic)
}
