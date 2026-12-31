//! Bare CFF (`FontFile3 /Subtype /Type1C`) support.
//!
//! PDFs embed Type1C fonts as a naked CFF program, which the text stack cannot
//! parse on its own. Wrapping that program in a minimal OpenType container
//! (`head`, `hhea`, `maxp`, `hmtx`, `cmap`, `post`, `name`, `CFF `) makes the
//! real outlines usable, so a page is drawn in the book's own typeface instead
//! of a substitute.
//!
//! Only what rendering needs is parsed: the head of the Top DICT, the charset
//! (so glyph names can be matched to characters) and the per-glyph advance in
//! each Type 2 charstring. Subroutines are left to the font engine, and
//! CID-keyed (ROS) programs are declined so the caller keeps its fallback.

use super::font::glyph_name_to_char;
use std::collections::BTreeMap;

/// The 391 predefined CFF strings (Adobe standard glyph names).
const STANDARD_STRINGS: [&str; 391] = [
    ".notdef",
    "space",
    "exclam",
    "quotedbl",
    "numbersign",
    "dollar",
    "percent",
    "ampersand",
    "quoteright",
    "parenleft",
    "parenright",
    "asterisk",
    "plus",
    "comma",
    "hyphen",
    "period",
    "slash",
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "colon",
    "semicolon",
    "less",
    "equal",
    "greater",
    "question",
    "at",
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "bracketleft",
    "backslash",
    "bracketright",
    "asciicircum",
    "underscore",
    "quoteleft",
    "a",
    "b",
    "c",
    "d",
    "e",
    "f",
    "g",
    "h",
    "i",
    "j",
    "k",
    "l",
    "m",
    "n",
    "o",
    "p",
    "q",
    "r",
    "s",
    "t",
    "u",
    "v",
    "w",
    "x",
    "y",
    "z",
    "braceleft",
    "bar",
    "braceright",
    "asciitilde",
    "exclamdown",
    "cent",
    "sterling",
    "fraction",
    "yen",
    "florin",
    "section",
    "currency",
    "quotesingle",
    "quotedblleft",
    "guillemotleft",
    "guilsinglleft",
    "guilsinglright",
    "fi",
    "fl",
    "endash",
    "dagger",
    "daggerdbl",
    "periodcentered",
    "paragraph",
    "bullet",
    "quotesinglbase",
    "quotedblbase",
    "quotedblright",
    "guillemotright",
    "ellipsis",
    "perthousand",
    "questiondown",
    "grave",
    "acute",
    "circumflex",
    "tilde",
    "macron",
    "breve",
    "dotaccent",
    "dieresis",
    "ring",
    "cedilla",
    "hungarumlaut",
    "ogonek",
    "caron",
    "emdash",
    "AE",
    "ordfeminine",
    "Lslash",
    "Oslash",
    "OE",
    "ordmasculine",
    "ae",
    "dotlessi",
    "lslash",
    "oslash",
    "oe",
    "germandbls",
    "onesuperior",
    "logicalnot",
    "mu",
    "trademark",
    "Eth",
    "onehalf",
    "plusminus",
    "Thorn",
    "onequarter",
    "divide",
    "brokenbar",
    "degree",
    "thorn",
    "threequarters",
    "twosuperior",
    "registered",
    "minus",
    "eth",
    "multiply",
    "threesuperior",
    "copyright",
    "Aacute",
    "Acircumflex",
    "Adieresis",
    "Agrave",
    "Aring",
    "Atilde",
    "Ccedilla",
    "Eacute",
    "Ecircumflex",
    "Edieresis",
    "Egrave",
    "Iacute",
    "Icircumflex",
    "Idieresis",
    "Igrave",
    "Ntilde",
    "Oacute",
    "Ocircumflex",
    "Odieresis",
    "Ograve",
    "Otilde",
    "Scaron",
    "Uacute",
    "Ucircumflex",
    "Udieresis",
    "Ugrave",
    "Yacute",
    "Ydieresis",
    "Zcaron",
    "aacute",
    "acircumflex",
    "adieresis",
    "agrave",
    "aring",
    "atilde",
    "ccedilla",
    "eacute",
    "ecircumflex",
    "edieresis",
    "egrave",
    "iacute",
    "icircumflex",
    "idieresis",
    "igrave",
    "ntilde",
    "oacute",
    "ocircumflex",
    "odieresis",
    "ograve",
    "otilde",
    "scaron",
    "uacute",
    "ucircumflex",
    "udieresis",
    "ugrave",
    "yacute",
    "ydieresis",
    "zcaron",
    "exclamsmall",
    "Hungarumlautsmall",
    "dollaroldstyle",
    "dollarsuperior",
    "ampersandsmall",
    "Acutesmall",
    "parenleftsuperior",
    "parenrightsuperior",
    "twodotenleader",
    "onedotenleader",
    "zerooldstyle",
    "oneoldstyle",
    "twooldstyle",
    "threeoldstyle",
    "fouroldstyle",
    "fiveoldstyle",
    "sixoldstyle",
    "sevenoldstyle",
    "eightoldstyle",
    "nineoldstyle",
    "commasuperior",
    "threequartersemdash",
    "periodsuperior",
    "questionsmall",
    "asuperior",
    "bsuperior",
    "centsuperior",
    "dsuperior",
    "esuperior",
    "isuperior",
    "lsuperior",
    "msuperior",
    "nsuperior",
    "osuperior",
    "rsuperior",
    "ssuperior",
    "tsuperior",
    "ff",
    "ffi",
    "ffl",
    "parenleftinferior",
    "parenrightinferior",
    "Circumflexsmall",
    "hyphensuperior",
    "Gravesmall",
    "Asmall",
    "Bsmall",
    "Csmall",
    "Dsmall",
    "Esmall",
    "Fsmall",
    "Gsmall",
    "Hsmall",
    "Ismall",
    "Jsmall",
    "Ksmall",
    "Lsmall",
    "Msmall",
    "Nsmall",
    "Osmall",
    "Psmall",
    "Qsmall",
    "Rsmall",
    "Ssmall",
    "Tsmall",
    "Usmall",
    "Vsmall",
    "Wsmall",
    "Xsmall",
    "Ysmall",
    "Zsmall",
    "colonmonetary",
    "onefitted",
    "rupiah",
    "Tildesmall",
    "exclamdownsmall",
    "centoldstyle",
    "Lslashsmall",
    "Scaronsmall",
    "Zcaronsmall",
    "Dieresissmall",
    "Brevesmall",
    "Caronsmall",
    "Dotaccentsmall",
    "Macronsmall",
    "figuredash",
    "hypheninferior",
    "Ogoneksmall",
    "Ringsmall",
    "Cedillasmall",
    "questiondownsmall",
    "oneeighth",
    "threeeighths",
    "fiveeighths",
    "seveneighths",
    "onethird",
    "twothirds",
    "zerosuperior",
    "foursuperior",
    "fivesuperior",
    "sixsuperior",
    "sevensuperior",
    "eightsuperior",
    "ninesuperior",
    "zeroinferior",
    "oneinferior",
    "twoinferior",
    "threeinferior",
    "fourinferior",
    "fiveinferior",
    "sixinferior",
    "seveninferior",
    "eightinferior",
    "nineinferior",
    "centinferior",
    "dollarinferior",
    "periodinferior",
    "commainferior",
    "Agravesmall",
    "Aacutesmall",
    "Acircumflexsmall",
    "Atildesmall",
    "Adieresissmall",
    "Aringsmall",
    "AEsmall",
    "Ccedillasmall",
    "Egravesmall",
    "Eacutesmall",
    "Ecircumflexsmall",
    "Edieresissmall",
    "Igravesmall",
    "Iacutesmall",
    "Icircumflexsmall",
    "Idieresissmall",
    "Ethsmall",
    "Ntildesmall",
    "Ogravesmall",
    "Oacutesmall",
    "Ocircumflexsmall",
    "Otildesmall",
    "Odieresissmall",
    "OEsmall",
    "Oslashsmall",
    "Ugravesmall",
    "Uacutesmall",
    "Ucircumflexsmall",
    "Udieresissmall",
    "Yacutesmall",
    "Thornsmall",
    "Ydieresissmall",
    "001.000",
    "001.001",
    "001.002",
    "001.003",
    "Black",
    "Bold",
    "Book",
    "Light",
    "Medium",
    "Regular",
    "Roman",
    "Semibold",
];

/// Wrap a bare CFF program in a minimal OpenType font.
///
/// Returns `None` for anything the renderer cannot use (wrong header, CID-keyed
/// program, truncated tables), so the caller keeps its substitute font.
pub fn wrap(cff: &[u8]) -> Option<Vec<u8>> {
    if cff.len() < 8 || cff[0] != 1 {
        return None;
    }
    let header_size = cff[2] as usize;
    let (_, after_names) = read_index(cff, header_size)?;
    let (tops, after_tops) = read_index(cff, after_names)?;
    let (strings, after_strings) = read_index(cff, after_tops)?;
    read_index(cff, after_strings)?; // global subroutines: unused here
    let top_range = *tops.first()?;
    let top = parse_dict(cff.get(top_range.0..top_range.1)?)?;
    if top.ros.is_some() {
        return None;
    }
    let (glyphs, _) = read_index(cff, top.charstrings?)?;
    let num_glyphs = glyphs.len();
    if num_glyphs == 0 || num_glyphs > 0xFFFF {
        return None;
    }

    let sids = read_charset(cff, top.charset.unwrap_or(0), num_glyphs)?;
    let name_of = |sid: u16| -> Option<String> {
        if (sid as usize) < STANDARD_STRINGS.len() {
            return Some(STANDARD_STRINGS[sid as usize].to_string());
        }
        let i = sid as usize - STANDARD_STRINGS.len();
        let (a, b) = *strings.get(i)?;
        Some(cff.get(a..b)?.iter().map(|&c| c as char).collect())
    };

    // Character -> glyph id, from the charset names. The PDF's own encoding
    // supplies the character for each code, so this is the only link needed.
    let mut cmap: BTreeMap<u32, u16> = BTreeMap::new();
    for (gid, &sid) in sids.iter().enumerate().skip(1) {
        if let Some(name) = name_of(sid) {
            if let Some(ch) = glyph_name_to_char(&name) {
                cmap.entry(ch as u32).or_insert(gid as u16);
            }
        }
    }

    let (default_width, nominal_width) = private_widths(cff, &top).unwrap_or((0.0, 0.0));
    let mut advances = Vec::with_capacity(num_glyphs);
    for &(a, b) in &glyphs {
        let cs = cff.get(a..b)?;
        advances.push(charstring_width(cs, default_width, nominal_width));
    }

    let upem = 1000u32;
    let (x_min, y_min, x_max, y_max) = top.bbox.unwrap_or((-100, -250, 900, 900));
    let tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"CFF ", cff.to_vec()),
        (*b"head", build_head(upem, x_min, y_min, x_max, y_max)),
        (*b"hhea", build_hhea(y_max, y_min, num_glyphs, &advances)),
        (*b"maxp", build_maxp(num_glyphs)),
        (*b"hmtx", build_hmtx(&advances)),
        (*b"cmap", build_cmap(&cmap)),
        (*b"post", build_post()),
        (*b"name", build_name()),
    ];
    Some(assemble(tables))
}

// -- INDEX / DICT -----------------------------------------------------------

/// Read a CFF INDEX, returning byte ranges of its items and the end offset.
fn read_index(data: &[u8], pos: usize) -> Option<(Vec<(usize, usize)>, usize)> {
    let count = u16::from_be_bytes([*data.get(pos)?, *data.get(pos + 1)?]) as usize;
    if count == 0 {
        return Some((Vec::new(), pos + 2));
    }
    let off_size = *data.get(pos + 2)? as usize;
    if !(1..=4).contains(&off_size) {
        return None;
    }
    let offsets_at = pos + 3;
    let mut offsets = Vec::with_capacity(count + 1);
    for i in 0..=count {
        let at = offsets_at + i * off_size;
        let mut v = 0usize;
        for k in 0..off_size {
            v = (v << 8) | *data.get(at + k)? as usize;
        }
        offsets.push(v);
    }
    let base = offsets_at + (count + 1) * off_size;
    let mut items = Vec::with_capacity(count);
    for i in 0..count {
        // CFF offsets are 1-based.
        let a = base + offsets[i].checked_sub(1)?;
        let b = base + offsets[i + 1].checked_sub(1)?;
        if b < a || b > data.len() {
            return None;
        }
        items.push((a, b));
    }
    Some((items, base + offsets[count].checked_sub(1)?))
}

#[derive(Default)]
struct TopDict {
    charset: Option<usize>,
    charstrings: Option<usize>,
    private: Option<(usize, usize)>,
    bbox: Option<(i16, i16, i16, i16)>,
    ros: Option<bool>,
}

fn parse_dict(data: &[u8]) -> Option<TopDict> {
    let mut out = TopDict::default();
    let mut stack: Vec<f64> = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        let b = data[i];
        match b {
            28 => {
                stack.push(i16::from_be_bytes([*data.get(i + 1)?, *data.get(i + 2)?]) as f64);
                i += 3;
            }
            29 => {
                let v = i32::from_be_bytes([
                    *data.get(i + 1)?,
                    *data.get(i + 2)?,
                    *data.get(i + 3)?,
                    *data.get(i + 4)?,
                ]);
                stack.push(v as f64);
                i += 5;
            }
            30 => {
                // Real number: packed decimal nibbles.
                let (v, next) = parse_real(data, i + 1)?;
                stack.push(v);
                i = next;
            }
            32..=246 => {
                stack.push(b as f64 - 139.0);
                i += 1;
            }
            247..=250 => {
                let v = (b as i32 - 247) * 256 + *data.get(i + 1)? as i32 + 108;
                stack.push(v as f64);
                i += 2;
            }
            251..=254 => {
                let v = -(b as i32 - 251) * 256 - *data.get(i + 1)? as i32 - 108;
                stack.push(v as f64);
                i += 2;
            }
            op => {
                let escape = op == 12;
                let op2 = if escape { *data.get(i + 1)? as u16 } else { 0 };
                match (op, op2) {
                    (15, _) => out.charset = stack.first().map(|v| *v as usize),
                    (17, _) => out.charstrings = stack.first().map(|v| *v as usize),
                    (18, _) => {
                        if stack.len() >= 2 {
                            out.private = Some((stack[1] as usize, stack[0] as usize));
                        }
                    }
                    (5, _) => {
                        if stack.len() >= 4 {
                            out.bbox = Some((
                                stack[0] as i16,
                                stack[1] as i16,
                                stack[2] as i16,
                                stack[3] as i16,
                            ));
                        }
                    }
                    (12, 30) => out.ros = Some(true),
                    _ => {}
                }
                stack.clear();
                i += if escape { 2 } else { 1 };
            }
        }
    }
    Some(out)
}

fn parse_real(data: &[u8], mut i: usize) -> Option<(f64, usize)> {
    let mut text = String::new();
    loop {
        let b = *data.get(i)?;
        i += 1;
        let mut done = false;
        for nibble in [b >> 4, b & 0x0F] {
            match nibble {
                0..=9 => text.push((b'0' + nibble) as char),
                0xA => text.push('.'),
                0xB => text.push('E'),
                0xC => text.push_str("E-"),
                0xE => text.push('-'),
                0xF => {
                    done = true;
                    break;
                }
                _ => {}
            }
        }
        if done {
            break;
        }
    }
    Some((text.parse().ok()?, i))
}

// -- Charset ----------------------------------------------------------------

fn read_charset(data: &[u8], offset: usize, num_glyphs: usize) -> Option<Vec<u16>> {
    let mut sids = Vec::with_capacity(num_glyphs);
    sids.push(0); // .notdef
    if offset == 0 {
        // ISOAdobe: the first 229 glyphs follow the standard order.
        for gid in 1..num_glyphs {
            sids.push(if gid <= 228 { gid as u16 } else { 0 });
        }
        return Some(sids);
    }
    if offset <= 2 {
        // Expert charsets: rare, and not worth a table here.
        return None;
    }
    let format = *data.get(offset)?;
    let mut i = offset + 1;
    match format {
        0 => {
            while sids.len() < num_glyphs {
                sids.push(u16::from_be_bytes([*data.get(i)?, *data.get(i + 1)?]));
                i += 2;
            }
        }
        1 | 2 => {
            let wide = format == 2;
            while sids.len() < num_glyphs {
                let first = u16::from_be_bytes([*data.get(i)?, *data.get(i + 1)?]);
                i += 2;
                let left = if wide {
                    let v = u16::from_be_bytes([*data.get(i)?, *data.get(i + 1)?]);
                    i += 2;
                    v
                } else {
                    let v = *data.get(i)? as u16;
                    i += 1;
                    v
                };
                for k in 0..=left {
                    if sids.len() >= num_glyphs {
                        break;
                    }
                    sids.push(first.wrapping_add(k));
                }
            }
        }
        _ => return None,
    }
    Some(sids)
}

fn private_widths(cff: &[u8], top: &TopDict) -> Option<(f64, f64)> {
    let (size, offset) = top.private?;
    let dict = cff.get(offset..offset + size)?;
    let mut stack: Vec<f64> = Vec::new();
    let mut i = 0usize;
    let mut default = 0.0;
    let mut nominal = 0.0;
    while i < dict.len() {
        let b = dict[i];
        match b {
            28 => {
                stack.push(i16::from_be_bytes([*dict.get(i + 1)?, *dict.get(i + 2)?]) as f64);
                i += 3;
            }
            29 => {
                let v = i32::from_be_bytes([
                    *dict.get(i + 1)?,
                    *dict.get(i + 2)?,
                    *dict.get(i + 3)?,
                    *dict.get(i + 4)?,
                ]);
                stack.push(v as f64);
                i += 5;
            }
            30 => {
                let (v, next) = parse_real(dict, i + 1)?;
                stack.push(v);
                i = next;
            }
            32..=246 => {
                stack.push(b as f64 - 139.0);
                i += 1;
            }
            247..=250 => {
                let v = (b as i32 - 247) * 256 + *dict.get(i + 1)? as i32 + 108;
                stack.push(v as f64);
                i += 2;
            }
            251..=254 => {
                let v = -(b as i32 - 251) * 256 - *dict.get(i + 1)? as i32 - 108;
                stack.push(v as f64);
                i += 2;
            }
            op => {
                match op {
                    20 => default = stack.first().copied().unwrap_or(0.0),
                    21 => nominal = stack.first().copied().unwrap_or(0.0),
                    _ => {}
                }
                stack.clear();
                i += if op == 12 { 2 } else { 1 };
            }
        }
    }
    Some((default, nominal))
}

/// Advance width from a Type 2 charstring: the optional leading delta before
/// the first stack-clearing operator. Absent means `default_width`.
fn charstring_width(cs: &[u8], default_width: f64, nominal_width: f64) -> u16 {
    let mut stack: Vec<f64> = Vec::new();
    let mut hint_count = 0usize;
    let mut i = 0usize;
    let width = |v: f64| -> u16 { (nominal_width + v).round().clamp(0.0, 65535.0) as u16 };
    while i < cs.len() {
        let b = cs[i];
        match b {
            28 => {
                if i + 2 >= cs.len() {
                    break;
                }
                stack.push(i16::from_be_bytes([cs[i + 1], cs[i + 2]]) as f64);
                i += 3;
            }
            32..=246 => {
                stack.push(b as f64 - 139.0);
                i += 1;
            }
            247..=250 => {
                if i + 1 >= cs.len() {
                    break;
                }
                stack.push(((b as i32 - 247) * 256 + cs[i + 1] as i32 + 108) as f64);
                i += 2;
            }
            251..=254 => {
                if i + 1 >= cs.len() {
                    break;
                }
                stack.push((-(b as i32 - 251) * 256 - cs[i + 1] as i32 - 108) as f64);
                i += 2;
            }
            // hstem, vstem, hstemhm, vstemhm
            1 | 3 | 18 | 23 => {
                if stack.len() % 2 == 1 {
                    return width(stack[0]);
                }
                hint_count += stack.len() / 2;
                stack.clear();
                i += 1;
            }
            // hintmask, cntrmask: an odd stack means a leading width too.
            19 | 20 => {
                if stack.len() % 2 == 1 {
                    return width(stack[0]);
                }
                hint_count += stack.len() / 2;
                stack.clear();
                i += 1 + hint_count.div_ceil(8);
            }
            // vmoveto (1 arg), hmoveto (1 arg)
            4 | 22 => {
                return if stack.len() > 1 {
                    width(stack[0])
                } else {
                    default_width as u16
                };
            }
            // rmoveto (2 args)
            21 => {
                return if stack.len() > 2 {
                    width(stack[0])
                } else {
                    default_width as u16
                };
            }
            // endchar (0, 4 or 5 args)
            14 => {
                return if stack.len() == 1 || stack.len() == 5 {
                    width(stack[0])
                } else {
                    default_width as u16
                };
            }
            _ => return default_width as u16,
        }
    }
    default_width as u16
}

// -- OpenType tables --------------------------------------------------------

fn build_head(upem: u32, x_min: i16, y_min: i16, x_max: i16, y_max: i16) -> Vec<u8> {
    let mut t = Vec::with_capacity(54);
    t.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // version
    t.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // fontRevision
    t.extend_from_slice(&0u32.to_be_bytes()); // checkSumAdjustment
    t.extend_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
    t.extend_from_slice(&0x0003u16.to_be_bytes()); // flags
    t.extend_from_slice(&(upem as u16).to_be_bytes()); // unitsPerEm
    t.extend_from_slice(&[0u8; 16]); // created + modified
    t.extend_from_slice(&x_min.to_be_bytes());
    t.extend_from_slice(&y_min.to_be_bytes());
    t.extend_from_slice(&x_max.to_be_bytes());
    t.extend_from_slice(&y_max.to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes()); // macStyle
    t.extend_from_slice(&8u16.to_be_bytes()); // lowestRecPPEM
    t.extend_from_slice(&2i16.to_be_bytes()); // fontDirectionHint
    t.extend_from_slice(&0i16.to_be_bytes()); // indexToLocFormat
    t.extend_from_slice(&0i16.to_be_bytes()); // glyphDataFormat
    t
}

fn build_hhea(y_max: i16, y_min: i16, num_glyphs: usize, advances: &[u16]) -> Vec<u8> {
    let ascender = y_max.max(0);
    let descender = y_min.min(0);
    let max_advance = advances.iter().copied().max().unwrap_or(0);
    let mut t = Vec::with_capacity(36);
    t.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    t.extend_from_slice(&ascender.to_be_bytes());
    t.extend_from_slice(&descender.to_be_bytes());
    t.extend_from_slice(&0i16.to_be_bytes()); // lineGap
    t.extend_from_slice(&max_advance.to_be_bytes());
    t.extend_from_slice(&0i16.to_be_bytes()); // minLeftSideBearing
    t.extend_from_slice(&0i16.to_be_bytes()); // minRightSideBearing
    t.extend_from_slice(&(max_advance as i16).to_be_bytes()); // xMaxExtent
    t.extend_from_slice(&1i16.to_be_bytes()); // caretSlopeRise
    t.extend_from_slice(&0i16.to_be_bytes()); // caretSlopeRun
    t.extend_from_slice(&0i16.to_be_bytes()); // caretOffset
    t.extend_from_slice(&[0u8; 8]); // reserved
    t.extend_from_slice(&0i16.to_be_bytes()); // metricDataFormat
    t.extend_from_slice(&(num_glyphs as u16).to_be_bytes());
    t
}

fn build_maxp(num_glyphs: usize) -> Vec<u8> {
    let mut t = Vec::with_capacity(6);
    t.extend_from_slice(&0x0000_5000u32.to_be_bytes()); // version 0.5 (CFF)
    t.extend_from_slice(&(num_glyphs as u16).to_be_bytes());
    t
}

fn build_hmtx(advances: &[u16]) -> Vec<u8> {
    let mut t = Vec::with_capacity(advances.len() * 4);
    for adv in advances {
        t.extend_from_slice(&adv.to_be_bytes());
        t.extend_from_slice(&0i16.to_be_bytes()); // lsb: outlines are exact
    }
    t
}

fn build_cmap(map: &BTreeMap<u32, u16>) -> Vec<u8> {
    // One segment per character: idDelta turns the code into the glyph id.
    let mut segments: Vec<(u16, u16, i16)> = Vec::with_capacity(map.len() + 1);
    for (&ch, &gid) in map {
        if ch > 0xFFFE {
            continue;
        }
        let code = ch as u16;
        let delta = (gid as i32 - code as i32) as i16;
        segments.push((code, code, delta));
    }
    segments.push((0xFFFF, 0xFFFF, 1));
    let seg_count = segments.len();
    let mut sub = Vec::with_capacity(16 + 8 * seg_count);
    sub.extend_from_slice(&4u16.to_be_bytes()); // format
    sub.extend_from_slice(&((16 + 8 * seg_count) as u16).to_be_bytes()); // length
    sub.extend_from_slice(&0u16.to_be_bytes()); // language
    sub.extend_from_slice(&((seg_count * 2) as u16).to_be_bytes()); // segCountX2
    let mut search = 1usize;
    let mut entry_selector = 0usize;
    while search * 2 <= seg_count {
        search *= 2;
        entry_selector += 1;
    }
    sub.extend_from_slice(&((search * 2) as u16).to_be_bytes()); // searchRange
    sub.extend_from_slice(&(entry_selector as u16).to_be_bytes());
    sub.extend_from_slice(&(((seg_count - search) * 2) as u16).to_be_bytes()); // rangeShift
    for s in &segments {
        sub.extend_from_slice(&s.1.to_be_bytes());
    }
    sub.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    for s in &segments {
        sub.extend_from_slice(&s.0.to_be_bytes());
    }
    for s in &segments {
        sub.extend_from_slice(&s.2.to_be_bytes());
    }
    for _ in &segments {
        sub.extend_from_slice(&0u16.to_be_bytes()); // idRangeOffset
    }

    let mut t = Vec::with_capacity(12 + sub.len());
    t.extend_from_slice(&0u16.to_be_bytes()); // version
    t.extend_from_slice(&1u16.to_be_bytes()); // numTables
    t.extend_from_slice(&3u16.to_be_bytes()); // platformID: Windows
    t.extend_from_slice(&1u16.to_be_bytes()); // encodingID: Unicode BMP
    t.extend_from_slice(&12u32.to_be_bytes()); // offset to subtable
    t.extend_from_slice(&sub);
    t
}

fn build_post() -> Vec<u8> {
    let mut t = Vec::with_capacity(32);
    t.extend_from_slice(&0x0003_0000u32.to_be_bytes()); // version 3.0
    t.extend_from_slice(&0i32.to_be_bytes()); // italicAngle
    t.extend_from_slice(&(-100i16).to_be_bytes()); // underlinePosition
    t.extend_from_slice(&50i16.to_be_bytes()); // underlineThickness
    t.extend_from_slice(&[0u8; 16]); // isFixedPitch + memory hints
    t
}

fn build_name() -> Vec<u8> {
    let name = "Ketab CFF";
    let utf16: Vec<u8> = name.encode_utf16().flat_map(|c| c.to_be_bytes()).collect();
    let mut t = Vec::with_capacity(18 + utf16.len());
    t.extend_from_slice(&0u16.to_be_bytes()); // format
    t.extend_from_slice(&1u16.to_be_bytes()); // count
    t.extend_from_slice(&18u16.to_be_bytes()); // stringOffset
    t.extend_from_slice(&3u16.to_be_bytes()); // platformID
    t.extend_from_slice(&1u16.to_be_bytes()); // encodingID
    t.extend_from_slice(&0x0409u16.to_be_bytes()); // languageID
    t.extend_from_slice(&1u16.to_be_bytes()); // nameID: family
    t.extend_from_slice(&(utf16.len() as u16).to_be_bytes());
    t.extend_from_slice(&0u16.to_be_bytes()); // offset
    t.extend_from_slice(&utf16);
    t
}

fn table_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    for chunk in data.chunks(4) {
        let mut word = [0u8; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum = sum.wrapping_add(u32::from_be_bytes(word));
    }
    sum
}

/// Assemble a TrueType/OpenType wrapper around the given tables.
fn assemble(mut tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|a| a.0);
    let count = tables.len() as u16;
    let mut search = 1u16;
    let mut entry_selector = 0u16;
    while search * 2 <= count {
        search *= 2;
        entry_selector += 1;
    }
    let mut out = Vec::with_capacity(12 + tables.len() * 16);
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&(search * 16).to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&((count - search) * 16).to_be_bytes());
    let mut offset = 12 + tables.len() * 16;
    let mut records: Vec<(usize, u32)> = Vec::with_capacity(tables.len());
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&table_checksum(data).to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        records.push((offset, table_checksum(data)));
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    // head.checkSumAdjustment: 0xB1B0AFBA minus the checksum of the whole file.
    let adjustment = 0xB1B0_AFBAu32.wrapping_sub(table_checksum(&out));
    if let Some((head_off, _)) = tables
        .iter()
        .zip(records.iter())
        .find(|(t, _)| &t.0 == b"head")
        .map(|(_, r)| *r)
    {
        let at = head_off + 8;
        if at + 4 <= out.len() {
            out[at..at + 4].copy_from_slice(&adjustment.to_be_bytes());
        }
    }
    out
}
