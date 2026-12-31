//! Image decoding and scaling.
//!
//! PNG/JPEG/BMP/TIFF/TGA/DDS/HDR/PNM are decoded in pure Rust. Anything else
//! (WebP, GIF, HEIC, ...) goes through the operating system codec, so no codec
//! library has to be linked in. Images are kept as a small mip pyramid, which
//! makes zoomed-out pages cheap and zoomed-in pages sharp.

use crate::raster::{Canvas, Pixmap, Rect};
use crate::zip::Archive;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;

/// Where a page's pixels live.
#[derive(Clone)]
pub enum ImageSource {
    File(PathBuf),
    Zip { archive: Arc<Archive>, index: usize },
}

impl ImageSource {
    pub fn read(&self) -> Result<Vec<u8>, String> {
        match self {
            ImageSource::File(p) => {
                std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()))
            }
            ImageSource::Zip { archive, index } => archive.read(*index),
        }
    }

    /// File extension, used as a decoder hint. TGA, DDS and ICO carry no magic
    /// bytes that `image` can sniff, so content detection alone decodes them as
    /// an empty page.
    pub fn hint(&self) -> String {
        match self {
            ImageSource::File(p) => p
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_string(),
            ImageSource::Zip { archive, index } => archive
                .entries
                .get(*index)
                .map(|e| e.name.rsplit('.').next().unwrap_or("").to_string())
                .unwrap_or_default(),
        }
    }
}

/// Largest edge we keep in memory by default; bigger scans are reduced on
/// decode so that memory stays predictable on low RAM machines.
pub const MAX_EDGE: u32 = 8192;
/// Default (and maximum) number of pyramid levels, including the full-size one.
pub const MAX_PYRAMID_LEVELS: usize = 12;
/// Smallest supported edge limit.
pub const MIN_EDGE: u32 = 512;
/// Smallest supported pyramid depth (full size + one halving).
pub const MIN_PYRAMID_LEVELS: usize = 2;
/// Edge limit suggested for the low-memory profile: a 4096 px scan is still
/// sharp on any screen an old PC is likely to drive, at a quarter of the pixels
/// of an 8192 px one.
pub const LOW_MEMORY_MAX_EDGE: u32 = 4096;
/// Pyramid depth suggested for the low-memory profile.
pub const LOW_MEMORY_PYRAMID_LEVELS: usize = 8;

/// Active runtime limits. A document opened after `configure_limits` decodes
/// with the new values; pyramids already built keep the levels they have.
static EDGE_LIMIT: AtomicU32 = AtomicU32::new(MAX_EDGE);
static PYRAMID_LEVELS_LIMIT: AtomicUsize = AtomicUsize::new(MAX_PYRAMID_LEVELS);

/// Set the runtime memory limits used by *future* decodes and pyramids.
///
/// `max_edge` is the longest side (in pixels) a decoded image may keep; larger
/// inputs are box-filtered down right after decoding. `max_pyramid_levels` is
/// the number of mip levels a pyramid may hold including the full-size image.
/// Values outside the supported ranges are clamped, so zero or absurd inputs
/// can never disable the limits or overflow: edge 512..=8192, levels 2..=12.
///
/// Call this before opening documents. Typical profiles:
/// * normal: `configure_limits(MAX_EDGE, MAX_PYRAMID_LEVELS)` (8192, 12)
/// * low memory: `configure_limits(LOW_MEMORY_MAX_EDGE, LOW_MEMORY_PYRAMID_LEVELS)`
///   (4096, 8)
pub fn configure_limits(max_edge: u32, max_pyramid_levels: usize) {
    EDGE_LIMIT.store(max_edge.clamp(MIN_EDGE, MAX_EDGE), Ordering::Relaxed);
    PYRAMID_LEVELS_LIMIT.store(
        max_pyramid_levels.clamp(MIN_PYRAMID_LEVELS, MAX_PYRAMID_LEVELS),
        Ordering::Relaxed,
    );
}

/// Active longest-side limit for decoded images (see `configure_limits`).
#[inline]
pub fn max_edge_limit() -> u32 {
    EDGE_LIMIT.load(Ordering::Relaxed)
}

/// Active pyramid depth limit (see `configure_limits`).
#[inline]
pub fn pyramid_level_limit() -> usize {
    PYRAMID_LEVELS_LIMIT.load(Ordering::Relaxed)
}

/// True when the active limits are tighter than the defaults, i.e. the
/// low-memory profile is in effect.
pub fn is_low_memory() -> bool {
    max_edge_limit() < MAX_EDGE || pyramid_level_limit() < MAX_PYRAMID_LEVELS
}

/// How many decoded page pyramids a document should keep cached for the active
/// profile. Normal: 4 pages, or 6 for comics/folders where neighbours are often
/// revisited. Low memory: 2 pages, or 3 for comics.
pub fn cache_page_limit(comic: bool) -> usize {
    match (is_low_memory(), comic) {
        (true, true) => 3,
        (true, false) => 2,
        (false, true) => 6,
        (false, false) => 4,
    }
}

pub fn decode_source(src: &ImageSource) -> Result<Pixmap, String> {
    let bytes = src.read()?;
    decode_bytes_hinted(&bytes, &src.hint())
}

fn format_from_ext(ext: &str) -> Option<image::ImageFormat> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "tga" => image::ImageFormat::Tga,
        "dds" => image::ImageFormat::Dds,
        "ico" => image::ImageFormat::Ico,
        "hdr" => image::ImageFormat::Hdr,
        "pnm" | "ppm" | "pgm" | "pbm" => image::ImageFormat::Pnm,
        "tif" | "tiff" => image::ImageFormat::Tiff,
        "bmp" => image::ImageFormat::Bmp,
        "gif" => image::ImageFormat::Gif,
        "png" | "apng" => image::ImageFormat::Png,
        "jpg" | "jpeg" | "jpe" | "jfif" => image::ImageFormat::Jpeg,
        "webp" => image::ImageFormat::WebP,
        _ => return None,
    })
}

/// Decode using the file extension when it names a format `image` cannot sniff,
/// then fall back to plain content detection.
pub fn decode_bytes_hinted(bytes: &[u8], ext: &str) -> Result<Pixmap, String> {
    if bytes.len() >= 16 {
        if let Some(fmt) = format_from_ext(ext) {
            let decoded = match fmt {
                // DDS is listed by `image` but has no decoder there, and its
                // ICO reader rejects PNG-compressed entries that are not RGBA.
                image::ImageFormat::Dds => decode_dds(bytes),
                image::ImageFormat::Ico => decode_ico(bytes),
                _ => image::load_from_memory_with_format(bytes, fmt)
                    .ok()
                    .map(|img| -> Pixmap {
                        let rgba = img.to_rgba8();
                        let (w, h) = rgba.dimensions();
                        Pixmap::from_rgba_straight(w as usize, h as usize, rgba.as_raw())
                    }),
            };
            if let Some(pm) = decoded {
                if pm.w > 0 && pm.h > 0 {
                    return Ok(limit_edge(pm, max_edge_limit()));
                }
            }
        }
    }
    decode_bytes(bytes)
}

/// ICO/CUR: pick the largest stored image and decode its payload directly.
///
/// `image`'s ICO reader insists PNG entries are RGBA, which rejects a large
/// share of real icons; the payload of an entry is a complete image (PNG, JPEG
/// or a device-independent bitmap), so it is decoded on its own.
fn decode_ico(bytes: &[u8]) -> Option<Pixmap> {
    if bytes.len() < 22 || bytes[0] != 0 || bytes[1] != 0 || bytes[3] != 0 {
        return None;
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    if count == 0 || count > 256 || bytes.len() < 6 + count * 16 {
        return None;
    }
    let mut entries: Vec<(u32, usize, usize)> = Vec::new();
    for i in 0..count {
        let e = &bytes[6 + i * 16..6 + i * 16 + 16];
        let w = if e[0] == 0 { 256 } else { e[0] as u32 };
        let h = if e[1] == 0 { 256 } else { e[1] as u32 };
        let len = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        if off >= bytes.len() || off + len > bytes.len() || len == 0 {
            continue;
        }
        entries.push((w * h, off, len));
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.0));
    for (_, off, len) in entries {
        let payload = &bytes[off..off + len];
        if let Ok(pm) = decode_bytes(payload) {
            return Some(pm);
        }
        if let Some(pm) = dib_to_pixmap(payload) {
            return Some(pm);
        }
    }
    None
}

/// Wrap a bare `BITMAPINFOHEADER` payload as a BMP file so `image` can read it.
/// Icon bitmaps store the height doubled (the AND mask adds a second copy), so
/// the height field is corrected before decoding.
fn dib_to_pixmap(dib: &[u8]) -> Option<Pixmap> {
    if dib.len() < 40 {
        return None;
    }
    let info_len = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
    if info_len < 40 || info_len > dib.len() {
        return None;
    }
    let height = i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]);
    let bit_count = u16::from_le_bytes([dib[14], dib[15]]);
    // Palette size for indexed bitmaps, so the pixel offset is right.
    let palette = if bit_count <= 8 {
        (1u32 << bit_count) * 4
    } else {
        0
    };
    let mut buf = Vec::with_capacity(14 + dib.len());
    let offset = 14 + info_len as u32 + palette;
    buf.extend_from_slice(b"BM");
    buf.extend_from_slice(&((14 + dib.len()) as u32).to_le_bytes());
    buf.extend_from_slice(&[0, 0, 0, 0]);
    buf.extend_from_slice(&offset.to_le_bytes());
    buf.extend_from_slice(dib);
    // Halve the doubled icon height in the copied header.
    let h = (height.abs() / 2).max(1);
    buf[14 + 8..14 + 12].copy_from_slice(&h.to_le_bytes());
    let img = image::load_from_memory_with_format(&buf, image::ImageFormat::Bmp).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    Some(Pixmap::from_rgba_straight(
        w as usize,
        h as usize,
        rgba.as_raw(),
    ))
}

/// Decode a DDS texture: uncompressed RGB or DXT1/DXT3/DXT5 blocks.
/// `image` advertises the format but ships no reader for it.
fn decode_dds(bytes: &[u8]) -> Option<Pixmap> {
    if bytes.len() < 132 || !bytes.starts_with(b"DDS ") {
        return None;
    }
    let h = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
    let w = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    // Sanity bound on header dimensions only: the decoded pixmap is reduced to
    // the active limit by the caller.
    if w == 0 || h == 0 || w > MAX_EDGE as usize * 4 || h > MAX_EDGE as usize * 4 {
        return None;
    }
    let pf_flags = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]);
    let four_cc = &bytes[84..88];
    let bit_count = u32::from_le_bytes([bytes[88], bytes[89], bytes[90], bytes[91]]) as usize;
    let mask = |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    let (rm, gm, bm, am) = (mask(92), mask(96), mask(100), mask(104));
    let (data_start, block) = if four_cc == b"DX10" {
        // The DXGI format lives in the 20-byte extension header.
        let dxgi = u32::from_le_bytes([
            bytes.get(128).copied()?,
            bytes.get(129).copied()?,
            bytes.get(130).copied()?,
            bytes.get(131).copied()?,
        ]);
        let block = match dxgi {
            71 | 72 => 1, // BC1
            74 | 75 => 2, // BC2
            77 | 78 => 3, // BC3
            _ => 0,
        };
        (148usize, block)
    } else {
        let block = match four_cc {
            b"DXT1" => 1,
            b"DXT2" | b"DXT3" => 2,
            b"DXT4" | b"DXT5" => 3,
            _ => 0,
        };
        (128usize, block)
    };
    if block == 0 && pf_flags & 0x40 == 0 {
        return None; // not uncompressed RGB either
    }
    let data = bytes.get(data_start..)?;
    let mut out = vec![0u8; w * h * 4];
    if block == 0 {
        let bpp = bit_count.max(8) / 8;
        if bpp < 2 || data.len() < w * h * bpp {
            return None;
        }
        let (rsh, gsh, bsh, ash) = (
            rm.trailing_zeros(),
            gm.trailing_zeros(),
            bm.trailing_zeros(),
            am.trailing_zeros(),
        );
        let (rmax, gmax, bmax, amax) = (
            (rm >> rsh) as f32,
            (gm >> gsh) as f32,
            (bm >> bsh) as f32,
            if am == 0 { 255.0 } else { (am >> ash) as f32 },
        );
        for i in 0..w * h {
            let mut v = 0u32;
            for k in 0..bpp {
                v |= (data[i * bpp + k] as u32) << (8 * k);
            }
            let ch = |m: u32, s: u32, max: f32| -> u8 {
                if m == 0 || max <= 0.0 {
                    255
                } else {
                    (((v & m) >> s) as f32 / max * 255.0) as u8
                }
            };
            out[i * 4] = ch(rm, rsh, rmax);
            out[i * 4 + 1] = ch(gm, gsh, gmax);
            out[i * 4 + 2] = ch(bm, bsh, bmax);
            out[i * 4 + 3] = if am == 0 { 255 } else { ch(am, ash, amax) };
        }
    } else {
        let block_bytes = if block == 1 { 8 } else { 16 };
        let bw = w.div_ceil(4);
        let bh = h.div_ceil(4);
        if data.len() < bw * bh * block_bytes {
            return None;
        }
        for by in 0..bh {
            for bx in 0..bw {
                let src = &data[(by * bw + bx) * block_bytes..];
                let mut rgba = [[0u8; 4]; 16];
                if block >= 2 {
                    // BC2: 4-bit explicit alpha; BC3: interpolated 3-bit alpha.
                    for i in 0..16 {
                        rgba[i][3] = if block == 2 {
                            let b = src[i / 2];
                            if i % 2 == 0 {
                                (b & 0x0F) * 17
                            } else {
                                (b >> 4) * 17
                            }
                        } else {
                            0
                        };
                    }
                    if block == 3 {
                        let a0 = src[0] as u16;
                        let a1 = src[1] as u16;
                        let mut table = [0u16; 8];
                        table[0] = a0;
                        table[1] = a1;
                        if a0 > a1 {
                            for i in 0..6u16 {
                                let w0 = 6 - i;
                                let w1 = 1 + i;
                                table[2 + i as usize] = (w0 * a0 + w1 * a1) / 7;
                            }
                        } else {
                            for i in 0..4u16 {
                                let w0 = 4 - i;
                                let w1 = 1 + i;
                                table[2 + i as usize] = (w0 * a0 + w1 * a1) / 5;
                            }
                            table[6] = 0;
                            table[7] = 255;
                        }
                        let mut bits = 0u64;
                        for k in 0..6 {
                            bits |= (src[2 + k] as u64) << (8 * k);
                        }
                        for (i, px) in rgba.iter_mut().enumerate() {
                            let idx = ((bits >> (3 * i)) & 7) as usize;
                            px[3] = table[idx] as u8;
                        }
                    }
                }
                let c = &src[if block == 1 { 0 } else { 8 }..];
                let c0 = u16::from_le_bytes([c[0], c[1]]);
                let c1 = u16::from_le_bytes([c[2], c[3]]);
                let to_rgb = |v: u16| -> [u8; 3] {
                    let r = ((v >> 11) & 0x1F) as u32;
                    let g = ((v >> 5) & 0x3F) as u32;
                    let b = (v & 0x1F) as u32;
                    [
                        ((r * 255 + 15) / 31) as u8,
                        ((g * 255 + 31) / 63) as u8,
                        ((b * 255 + 15) / 31) as u8,
                    ]
                };
                let (p0, p1) = (to_rgb(c0), to_rgb(c1));
                let mut pal = [[0u8; 4]; 4];
                pal[0] = [p0[0], p0[1], p0[2], 255];
                pal[1] = [p1[0], p1[1], p1[2], 255];
                let four = block >= 2 || c0 > c1;
                if four {
                    pal[2] = [
                        ((2 * p0[0] as u32 + p1[0] as u32) / 3) as u8,
                        ((2 * p0[1] as u32 + p1[1] as u32) / 3) as u8,
                        ((2 * p0[2] as u32 + p1[2] as u32) / 3) as u8,
                        255,
                    ];
                    pal[3] = [
                        ((p0[0] as u32 + 2 * p1[0] as u32) / 3) as u8,
                        ((p0[1] as u32 + 2 * p1[1] as u32) / 3) as u8,
                        ((p0[2] as u32 + 2 * p1[2] as u32) / 3) as u8,
                        255,
                    ];
                } else {
                    pal[2] = [
                        ((p0[0] as u32 + p1[0] as u32) / 2) as u8,
                        ((p0[1] as u32 + p1[1] as u32) / 2) as u8,
                        ((p0[2] as u32 + p1[2] as u32) / 2) as u8,
                        255,
                    ];
                    pal[3] = [0, 0, 0, 0];
                }
                let mut bits = 0u32;
                for k in 0..4 {
                    bits |= (c[4 + k] as u32) << (8 * k);
                }
                for (i, px) in rgba.iter_mut().enumerate() {
                    let idx = ((bits >> (2 * i)) & 3) as usize;
                    let cc = pal[idx];
                    px[0] = cc[0];
                    px[1] = cc[1];
                    px[2] = cc[2];
                    if block == 1 {
                        px[3] = cc[3];
                    }
                }
                for (i, px) in rgba.iter().enumerate() {
                    let x = bx * 4 + (i % 4);
                    let y = by * 4 + (i / 4);
                    if x < w && y < h {
                        let o = (y * w + x) * 4;
                        out[o..o + 4].copy_from_slice(px);
                    }
                }
            }
        }
    }
    Some(Pixmap::from_rgba_straight(w, h, &out))
}

pub fn decode_bytes(bytes: &[u8]) -> Result<Pixmap, String> {
    if bytes.len() < 16 {
        return Err("image data is empty".into());
    }
    // Read the limit once so a concurrent `configure_limits` cannot make the
    // decode path and the WIC scaler disagree within one image.
    let max_edge = max_edge_limit();
    if let Some(pm) = decode_with_image_crate(bytes) {
        return Ok(limit_edge(pm, max_edge));
    }
    #[cfg(windows)]
    {
        if let Ok(pm) = wic::decode(bytes, max_edge) {
            return Ok(limit_edge(pm, max_edge));
        }
    }
    Err("unsupported image format".into())
}

fn decode_with_image_crate(bytes: &[u8]) -> Option<Pixmap> {
    let img = image::load_from_memory(bytes).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    Some(Pixmap::from_rgba_straight(
        w as usize,
        h as usize,
        rgba.as_raw(),
    ))
}

fn limit_edge(pm: Pixmap, max_edge: u32) -> Pixmap {
    let (w, h) = (pm.w as u64, pm.h as u64);
    let big = w.max(h);
    let max_edge = max_edge.clamp(MIN_EDGE, MAX_EDGE) as u64;
    if big <= max_edge {
        return pm;
    }
    // Round to nearest (half up), never below one pixel. Integer arithmetic
    // makes the longer side come out as exactly `max_edge` and avoids float
    // rounding surprises for huge inputs.
    let nw = ((w * max_edge + big / 2) / big).max(1) as u32;
    let nh = ((h * max_edge + big / 2) / big).max(1) as u32;
    resize(pm, nw, nh)
}

/// Box-filtered (area averaged) resize of a premultiplied image.
///
/// Destination pixel `i` averages every source pixel its area overlaps:
/// source span `[floor(i * src / dst), ceil((i + 1) * src / dst))`, at least
/// one pixel - the same rule as the original floating-point version, but the
/// spans are computed once with exact integer arithmetic instead of per pixel
/// with floats. Each channel is truncated after division, as before.
pub fn resize(src: Pixmap, nw: u32, nh: u32) -> Pixmap {
    let nw = nw.max(1) as usize;
    let nh = nh.max(1) as usize;
    let (sw, sh) = (src.w, src.h);
    if nw == sw && nh == sh {
        return src;
    }
    if sw == 0 || sh == 0 || src.px.len() < sw * sh {
        // Degenerate empty source: keep the requested shape, never read out of
        // bounds.
        return Pixmap {
            w: nw,
            h: nh,
            px: vec![0u32; nw * nh],
        };
    }
    // Source span of destination index `i` along one axis.
    let span = |i: usize, dst: usize, src_n: usize| -> (usize, usize) {
        let a = (i as u64 * src_n as u64 / dst as u64) as usize;
        let b = (((i as u64 + 1) * src_n as u64 + dst as u64 - 1) / dst as u64) as usize;
        let a = a.min(src_n - 1);
        (a, b.clamp(a + 1, src_n))
    };
    let cols: Vec<(usize, usize)> = (0..nw).map(|x| span(x, nw, sw)).collect();
    let rows: Vec<(usize, usize)> = (0..nh).map(|y| span(y, nh, sh)).collect();
    let src_px = &src.px;
    let mut px = vec![0u32; nw * nh];
    // Fast path: every destination pixel covers exactly one source pixel (plain
    // magnification, or a non-uniform stretch where spans happen to be 1:1).
    // The average of one pixel is the pixel itself.
    if cols.iter().all(|&(a, b)| b == a + 1) && rows.iter().all(|&(a, b)| b == a + 1) {
        for (y, &(y0, _)) in rows.iter().enumerate() {
            let src_row = &src_px[y0 * sw..y0 * sw + sw];
            let dst_row = &mut px[y * nw..(y + 1) * nw];
            for (dst, &(x0, _)) in dst_row.iter_mut().zip(cols.iter()) {
                *dst = src_row[x0];
            }
        }
        return Pixmap { w: nw, h: nh, px };
    }
    for (y, &(y0, y1)) in rows.iter().enumerate() {
        let dst_row = &mut px[y * nw..(y + 1) * nw];
        let ny = (y1 - y0) as u64;
        for (x, &(x0, x1)) in cols.iter().enumerate() {
            // Wide accumulators: 255 * 8192 * 8192 no longer wraps (the old
            // u32 accumulators overflowed when a destination pixel averaged
            // more than ~16.8 million source pixels).
            let (mut sr, mut sg, mut sb, mut sa) = (0u64, 0u64, 0u64, 0u64);
            for yy in y0..y1 {
                let row = &src_px[yy * sw..yy * sw + sw];
                for &p in &row[x0..x1] {
                    sr += (p & 0xFF) as u64;
                    sg += ((p >> 8) & 0xFF) as u64;
                    sb += ((p >> 16) & 0xFF) as u64;
                    sa += (p >> 24) as u64;
                }
            }
            let n = (x1 - x0) as u64 * ny;
            // In the common case the sums fit in 32 bits; 32-bit division is
            // several times faster than 64-bit division on old CPUs.
            dst_row[x] = if (sr | sg | sb | sa) <= u32::MAX as u64 {
                let n = n as u32;
                (sr as u32 / n)
                    | ((sg as u32 / n) << 8)
                    | ((sb as u32 / n) << 16)
                    | ((sa as u32 / n) << 24)
            } else {
                ((sr / n) as u32)
                    | (((sg / n) as u32) << 8)
                    | (((sb / n) as u32) << 16)
                    | (((sa / n) as u32) << 24)
            };
        }
    }
    Pixmap { w: nw, h: nh, px }
}

fn halve(src: &Pixmap) -> Pixmap {
    let (sw, sh) = (src.w, src.h);
    debug_assert!(
        sw >= 2 && sh >= 2 && src.px.len() >= sw * sh,
        "halve expects a 2D pyramid level"
    );
    let nw = (sw / 2).max(1);
    let nh = (sh / 2).max(1);
    let mut px = vec![0u32; nw * nh];
    // Even bytes of a pixel (R at bits 0..8, B at bits 16..24) packed as two
    // 16-bit lanes; odd bytes (G, A) share a second register. Summing four
    // 8-bit values per lane stays below 1024, so lanes never carry into each
    // other and the rounding of (sum + 2) / 4 can be done for both channels
    // with one shift.
    const EVEN: u32 = 0x00FF_00FF;
    const ROUND: u32 = 0x0002_0002;
    for y in 0..nh {
        let y0 = y * 2;
        // Odd heights/widths duplicate the last row/column, exactly like the
        // original box filter, so the coarse level still covers the full page.
        let y1 = (y0 + 1).min(sh - 1);
        let row0 = &src.px[y0 * sw..y0 * sw + sw];
        let row1 = &src.px[y1 * sw..y1 * sw + sw];
        let dst = &mut px[y * nw..(y + 1) * nw];
        for x in 0..nw {
            let x0 = x * 2;
            let x1 = (x0 + 1).min(sw - 1);
            let (p00, p10, p01, p11) = (row0[x0], row0[x1], row1[x0], row1[x1]);
            let even = ((p00 & EVEN) + (p10 & EVEN) + (p01 & EVEN) + (p11 & EVEN) + ROUND) >> 2;
            let odd = (((p00 >> 8) & EVEN)
                + ((p10 >> 8) & EVEN)
                + ((p01 >> 8) & EVEN)
                + ((p11 >> 8) & EVEN)
                + ROUND)
                >> 2;
            // After the shift each result still sits in its original byte
            // position (R/G in bits 0..8, B/A in bits 16..24); the bits that
            // the shift pulled down into bits 8..16 are the division remainder
            // and are masked off by EVEN.
            dst[x] = (even & EVEN) | ((odd & EVEN) << 8);
        }
    }
    Pixmap { w: nw, h: nh, px }
}

/// Multi-resolution copy of a page image.
pub struct Pyramid {
    pub w: u32,
    pub h: u32,
    pub levels: Vec<Pixmap>,
}

impl Pyramid {
    /// Build the mip pyramid of `pm`.
    ///
    /// Levels keep halving while both sides still have at least two pixels and
    /// the *longer* side is above 160 px, up to `pyramid_level_limit()` levels.
    /// The old check stopped as soon as either side reached 160 px, so a
    /// 4000x120 banner or a tall strip got no mip levels at all and was
    /// minified straight from full resolution.
    pub fn new(pm: Pixmap) -> Self {
        let w = pm.w as u32;
        let h = pm.h as u32;
        let max_levels = pyramid_level_limit().clamp(MIN_PYRAMID_LEVELS, MAX_PYRAMID_LEVELS);
        let mut levels = Vec::with_capacity(max_levels);
        levels.push(pm);
        while levels.len() < max_levels {
            let last = match levels.last() {
                Some(l) => l,
                None => break,
            };
            if last.w < 2 || last.h < 2 || last.w.max(last.h) <= 160 {
                break;
            }
            let next = halve(last);
            // A one-pixel side cannot shrink, so stop instead of pushing
            // identical dimensions forever.
            if next.w == last.w && next.h == last.h {
                break;
            }
            levels.push(next);
        }
        Self { w, h, levels }
    }

    /// Pyramid level to sample at `scale`: the finest level that is still at
    /// least as large as the page on screen, i.e. `floor(log2(1 / scale))`,
    /// clamped to the levels that exist. Full resolution is used at 1:1 and
    /// above; invalid scales fall back to it too.
    fn level_for(&self, scale: f32) -> usize {
        let last = self.levels.len().saturating_sub(1);
        if !(scale > 0.0 && scale < 1.0) {
            return 0;
        }
        // Equivalent to floor(log2(1 / scale)) without relying on float log2
        // and float-to-int casts for NaN/inf/subnormal inputs.
        let mut lvl = 0usize;
        let mut s = 1.0f32; // page scale represented by `lvl`
        while lvl < last && s * 0.5 >= scale {
            s *= 0.5;
            lvl += 1;
        }
        lvl
    }

    /// Fill `canvas` with the requested page rectangle at the given zoom.
    ///
    /// Destination pixel centres are mapped onto the selected mip level with a
    /// half-texel offset (so 100% zoom stays crisp), bilinearly sampled in
    /// premultiplied RGBA and composited over white paper.
    ///
    /// This is the hot loop for every tile of a raster page, so the mapping is
    /// split out of the pixel loop: each destination column and row gets its
    /// two source indices and a 1/256 fixed-point weight once, up front.
    /// The inner loop is then integer-only - no divisions, floors, clamps or
    /// float conversions per pixel - with two channels interpolated per u32
    /// register (SWAR). Interpolation rounds to nearest and stays within about
    /// two 8-bit steps of the old floating-point bilinear filter.
    pub fn sample_into(&self, canvas: &mut Canvas, rect: Rect, scale: f32) {
        let (cw, ch) = (canvas.w, canvas.h);
        if cw == 0 || ch == 0 || self.w == 0 || self.h == 0 || !(scale > 0.0 && scale.is_finite()) {
            return;
        }
        if !(rect.x0.is_finite()
            && rect.y0.is_finite()
            && rect.x1.is_finite()
            && rect.y1.is_finite())
        {
            return;
        }
        let lvl = self.level_for(scale);
        let level = match self.levels.get(lvl) {
            Some(l) => l,
            None => return,
        };
        let (lw, lh) = (level.w, level.h);
        if lw == 0 || lh == 0 || level.px.len() < lw * lh || canvas.px.len() < cw * ch {
            return;
        }
        // Page units -> texels of this level. Using the level's real size (not
        // `1 << lvl`) keeps non-power-of-two odd sizes correctly aligned.
        let fx = lw as f32 / self.w as f32;
        let fy = lh as f32 / self.h as f32;
        let cols: Vec<ColTap> = (0..cw)
            .map(|x| {
                let (x0, x1, wx) = make_tap(rect.x0, x, scale, fx, lw);
                ColTap { x0, x1, wx }
            })
            .collect();
        let rows: Vec<RowTap> = (0..ch)
            .map(|y| {
                let (y0, y1, wy) = make_tap(rect.y0, y, scale, fy, lh);
                RowTap {
                    off0: y0 * lw,
                    off1: y1 * lw,
                    wy,
                }
            })
            .collect();
        let src = &level.px[..lw * lh];
        let dst = &mut canvas.px[..cw * ch];

        // Fast path: every weight is zero, i.e. every sample lands exactly on
        // a texel centre (100% zoom with pixel-aligned tiles is the common
        // case). Bilinear would return the texel unchanged, so read it directly.
        if cols.iter().all(|c| c.wx == 0) && rows.iter().all(|r| r.wy == 0) {
            for (y, r) in rows.iter().enumerate() {
                let src_row = &src[r.off0..r.off0 + lw];
                let dst_row = &mut dst[y * cw..(y + 1) * cw];
                for (d, c) in dst_row.iter_mut().zip(cols.iter()) {
                    *d = over_white(src_row[c.x0]);
                }
            }
            return;
        }

        for (y, r) in rows.iter().enumerate() {
            // Row taps are already multiplied by the level width, so a row is
            // just a slice and an offset; no index multiplication per pixel.
            let row0 = &src[r.off0..r.off0 + lw];
            let row1 = &src[r.off1..r.off1 + lw];
            let wy = r.wy;
            let dst_row = &mut dst[y * cw..(y + 1) * cw];
            for (d, c) in dst_row.iter_mut().zip(cols.iter()) {
                // Bilinear is separable: interpolate both rows horizontally,
                // then blend the two results vertically.
                let top = mix_pixels(row0[c.x0], row0[c.x1], c.wx);
                let bottom = mix_pixels(row1[c.x0], row1[c.x1], c.wx);
                *d = over_white(mix_pixels(top, bottom, wy));
            }
        }
    }
}

/// One horizontal tap: source columns `x0`/`x1`, with weight `wx / 256` on
/// `x1` and `(256 - wx) / 256` on `x0`.
#[derive(Clone, Copy)]
struct ColTap {
    x0: usize,
    x1: usize,
    wx: u32,
}

/// One vertical tap: source rows starting at `off0`/`off1` (already scaled by
/// the level width), with weight `wy / 256` on the second row.
#[derive(Clone, Copy)]
struct RowTap {
    off0: usize,
    off1: usize,
    wy: u32,
}

/// Map the centre of destination pixel `i` onto `src_len` source texels.
///
/// `origin` is the page coordinate of destination pixel 0, `gain` converts
/// page units to texels of the chosen level. Texel centres sit at `k + 0.5`,
/// hence the `-0.5`: without it an unscaled page would be resampled half a
/// pixel off, which blurs fine line art. The coordinate is clamped to the
/// source (out-of-page samples replicate the edge texel) and converted to a
/// pair of indices plus a 1/256 fixed-point weight for the second one.
#[inline]
fn make_tap(origin: f32, i: usize, scale: f32, gain: f32, src_len: usize) -> (usize, usize, u32) {
    let last = src_len - 1;
    let raw = (origin + (i as f32 + 0.5) / scale) * gain - 0.5;
    // `f32::min/max` ignore NaN, so an undefined coordinate falls back to 0
    // (the old code propagated NaN into the composite); huge values clamp.
    let s = raw.max(0.0).min(last as f32);
    let i0 = (s as usize).min(last);
    let frac = s - i0 as f32;
    // round(frac * 256), clamped so an s of exactly `last` cannot overshoot.
    let w = ((frac * 256.0 + 0.5) as u32).min(256);
    (i0, (i0 + 1).min(last), w)
}

/// Bilinearly blend two premultiplied RGBA pixels with weight `w / 256` on
/// `b` and `(256 - w) / 256` on `a`, rounding each channel to nearest.
///
/// Two 8-bit channels are processed per `u32` as 16-bit lanes (R with B, G
/// with A). A weighted lane sum is at most 255 * 256 + 128, which fits in 16
/// bits, so lanes never carry into one another and the `>> 8` divides both at
/// once. A negative weight is impossible: callers pass `w <= 256`.
#[inline(always)]
fn mix_pixels(a: u32, b: u32, w: u32) -> u32 {
    const EVEN: u32 = 0x00FF_00FF; // R at bits 0..8, B at bits 16..24
    const ROUND: u32 = 0x0080_0080; // +128 in each 16-bit lane: round to nearest
    let iw = 256 - w;
    let even = ((a & EVEN) * iw + (b & EVEN) * w + ROUND) >> 8;
    // G and A are moved down into the same even-byte lanes for the multiply.
    let odd = (((a >> 8) & EVEN) * iw + ((b >> 8) & EVEN) * w + ROUND) >> 8;
    // After the shared shift the results are back in their byte lanes: R and
    // G in bits 0..8, B and A in bits 16..24. The bits in between are the
    // fractional remainder of the division and are masked off.
    (even & EVEN) | ((odd & EVEN) << 8)
}

/// Composite one premultiplied RGBA texel over opaque white paper, returning
/// opaque RGBA.
///
/// For premultiplied colour `c` with alpha `a`, "over white" is
/// `c + 255 * (1 - a / 255) = c + 255 - a`. Opaque texels (the common case for
/// scans and photos) pass through untouched, which keeps the branch perfectly
/// predictable for opaque pages while transparent PNG areas still blend
/// correctly.
#[inline(always)]
fn over_white(p: u32) -> u32 {
    let a = p >> 24;
    if a == 255 {
        return p;
    }
    // a == 0 is white for any premultiplied colour, but compute uniformly.
    let add = 255 - a;
    let r = ((p & 0xFF) + add).min(255);
    let g = (((p >> 8) & 0xFF) + add).min(255);
    let b = (((p >> 16) & 0xFF) + add).min(255);
    r | (g << 8) | (b << 16) | 0xFF00_0000
}

/// Decode any supported image file into a pyramid.
pub fn open_pyramid(src: &ImageSource) -> Result<Arc<Pyramid>, String> {
    let pm = decode_source(src)?;
    Ok(Arc::new(Pyramid::new(pm)))
}

/// Read the pixel size from an image header without decoding the pixels.
pub fn probe_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 16 {
        return None;
    }
    // PNG
    if bytes.len() >= 24
        && bytes[0] == 0x89
        && &bytes[1..4] == b"PNG"
        && bytes[4] == 0x0D
        && bytes[5] == 0x0A
        && bytes[6] == 0x1A
        && bytes[7] == 0x0A
    {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    // GIF
    if bytes.starts_with(b"GIF8") && bytes.len() >= 10 {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    // JPEG: walk the marker segments until a frame header.
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if marker == 0xFF {
                i += 1;
                continue;
            }
            if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
                i += 2;
                continue;
            }
            let seg = ((bytes[i + 2] as usize) << 8) | bytes[i + 3] as usize;
            let is_sof = (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
            if is_sof {
                let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                if w > 0 && h > 0 {
                    return Some((w, h));
                }
            }
            if seg < 2 {
                break;
            }
            i += 2 + seg;
        }
    }
    // WebP
    if bytes.len() >= 30 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        let chunk = &bytes[12..16];
        if chunk == b"VP8X" {
            let w = 1 + (bytes[24] as u32 | (bytes[25] as u32) << 8 | (bytes[26] as u32) << 16);
            let h = 1 + (bytes[27] as u32 | (bytes[28] as u32) << 8 | (bytes[29] as u32) << 16);
            return Some((w, h));
        }
        if chunk == b"VP8L" && bytes.len() >= 25 {
            let b = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            return Some(((b & 0x3FFF) + 1, ((b >> 14) & 0x3FFF) + 1));
        }
        if chunk == b"VP8 " && bytes.len() >= 30 {
            let w = u16::from_le_bytes([bytes[26], bytes[27]]) as u32 & 0x3FFF;
            let h = u16::from_le_bytes([bytes[28], bytes[29]]) as u32 & 0x3FFF;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
    }
    // BMP
    if bytes.starts_with(b"BM") && bytes.len() >= 26 {
        let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    // TIFF
    if bytes.len() > 8
        && ((bytes[0] == 0x49 && bytes[1] == 0x49 && bytes[2] == 42 && bytes[3] == 0)
            || (bytes[0] == 0x4D && bytes[1] == 0x4D && bytes[2] == 0 && bytes[3] == 42))
    {
        if let Some(size) = tiff_size(bytes) {
            return Some(size);
        }
    }
    // HEIF/AVIF: look for an ispe box.
    if bytes.len() > 12 && (&bytes[4..8] == b"ftyp") {
        if let Some(i) = find_bytes(&bytes[..bytes.len().min(4096)], b"ispe") {
            if i + 12 <= bytes.len() {
                let w =
                    u32::from_be_bytes([bytes[i + 4], bytes[i + 5], bytes[i + 6], bytes[i + 7]]);
                let h =
                    u32::from_be_bytes([bytes[i + 8], bytes[i + 9], bytes[i + 10], bytes[i + 11]]);
                if w > 0 && h > 0 {
                    return Some((w, h));
                }
            }
        }
    }
    // ICO / CUR: ICONDIR plus one entry per stored image; report the largest.
    if bytes.len() >= 22
        && bytes[0] == 0
        && bytes[1] == 0
        && (bytes[2] == 1 || bytes[2] == 2)
        && bytes[3] == 0
    {
        if let Some(size) = ico_size(bytes) {
            return Some(size);
        }
    }
    // DDS: "DDS " magic, then dwHeight at 12 and dwWidth at 16 (little endian).
    if bytes.starts_with(b"DDS ") && bytes.len() >= 20 {
        let h = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let w = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    // Radiance HDR: text header with a "-Y h +X w" resolution line.
    if (bytes.starts_with(b"#?RADIANCE") || bytes.starts_with(b"#?RGBE")) && bytes.len() > 16 {
        if let Some(size) = hdr_size(bytes) {
            return Some(size);
        }
    }
    // PNM: P1..P6 followed by width and height.
    if bytes.len() > 6 && bytes[0] == b'P' && (b'1'..=b'6').contains(&bytes[1]) {
        if let Some(size) = pnm_size(bytes) {
            return Some(size);
        }
    }
    // TGA has no magic number, so it is tested last and strictly: colour map
    // and image type must be legal, the depth sane, and the size non-zero.
    if bytes.len() > 18 && tga_like(bytes) {
        let w = u16::from_le_bytes([bytes[12], bytes[13]]) as u32;
        let h = u16::from_le_bytes([bytes[14], bytes[15]]) as u32;
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    None
}

/// ICO/CUR directory: pick the largest stored image, and reject anything whose
/// directory does not line up with the file (TGA data can otherwise pass the
/// magic-byte test).
fn ico_size(b: &[u8]) -> Option<(u32, u32)> {
    let count = u16::from_le_bytes([b[4], b[5]]) as usize;
    if count == 0 || count > 256 || b.len() < 6 + count * 16 {
        return None;
    }
    let mut best = (0u32, 0u32);
    for i in 0..count {
        let e = &b[6 + i * 16..6 + i * 16 + 16];
        let w = if e[0] == 0 { 256 } else { e[0] as u32 };
        let h = if e[1] == 0 { 256 } else { e[1] as u32 };
        let off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        let len = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        if off < 6 + count * 16 || off + len > b.len() {
            return None;
        }
        if w * h > best.0 * best.1 {
            best = (w, h);
        }
    }
    if best.0 > 0 && best.1 > 0 {
        Some(best)
    } else {
        None
    }
}

/// Header-only sanity check for uncompressed/RLE TGA (which has no magic).
fn tga_like(b: &[u8]) -> bool {
    let cmap_type = b[1];
    let image_type = b[2];
    let depth = b[16];
    matches!(cmap_type, 0 | 1)
        && matches!(image_type, 1 | 2 | 3 | 9 | 10 | 11)
        && matches!(depth, 8 | 15 | 16 | 24 | 32)
}

/// Radiance HDR stores resolution as `-Y <height> +X <width>`.
fn hdr_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let head = &bytes[..bytes.len().min(4096)];
    // The scanline data after the header is binary, so this cannot require valid
    // UTF-8: a lossy view still exposes the ASCII resolution line.
    let text = String::from_utf8_lossy(head);
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("-Y ") {
            let mut it = rest.split_whitespace();
            let h: u32 = it.next()?.parse().ok()?;
            if it.next()? != "+X" {
                return None;
            }
            let w: u32 = it.next()?.parse().ok()?;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
            return None;
        }
    }
    None
}

/// PNM header: magic, optional comments, then width and height.
fn pnm_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    let mut vals: Vec<u32> = Vec::new();
    while vals.len() < 2 && i < bytes.len() {
        match bytes[i] {
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            c if c.is_ascii_whitespace() => i += 1,
            c if c.is_ascii_digit() => {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                vals.push(std::str::from_utf8(&bytes[start..i]).ok()?.parse().ok()?);
            }
            _ => return None,
        }
    }
    if vals.len() == 2 && vals[0] > 0 && vals[1] > 0 {
        Some((vals[0], vals[1]))
    } else {
        None
    }
}

fn find_bytes(data: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || data.len() < needle.len() {
        return None;
    }
    (0..=data.len() - needle.len()).find(|&i| &data[i..i + needle.len()] == needle)
}

fn tiff_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let le = bytes.starts_with(b"II");
    let rd16 = |o: usize| -> u32 {
        if o + 2 > bytes.len() {
            return 0;
        }
        if le {
            u16::from_le_bytes([bytes[o], bytes[o + 1]]) as u32
        } else {
            u16::from_be_bytes([bytes[o], bytes[o + 1]]) as u32
        }
    };
    let rd32 = |o: usize| -> u32 {
        if o + 4 > bytes.len() {
            return 0;
        }
        if le {
            u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
        } else {
            u32::from_be_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
        }
    };
    let ifd = rd32(4) as usize;
    if ifd + 2 > bytes.len() {
        return None;
    }
    let count = rd16(ifd) as usize;
    let mut width = 0u32;
    let mut height = 0u32;
    for i in 0..count.min(512) {
        let e = ifd + 2 + i * 12;
        if e + 12 > bytes.len() {
            break;
        }
        let tag = rd16(e);
        let value = match rd16(e + 2) {
            3 => rd16(e + 8),
            _ => rd32(e + 8),
        };
        match tag {
            256 => width = value,
            257 => height = value,
            _ => {}
        }
    }
    if width > 0 && height > 0 {
        Some((width, height))
    } else {
        None
    }
}

#[cfg(windows)]
mod wic {
    use crate::raster::Pixmap;
    use std::sync::Once;
    use windows::core::Interface;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::*;

    static INIT: Once = Once::new();

    fn init_com() {
        INIT.call_once(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        });
    }

    fn factory() -> Result<IWICImagingFactory, String> {
        unsafe {
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| e.to_string())
        }
    }

    /// Decode with the OS codec (covers WebP, GIF, HEIC, AVIF, ...).
    /// `max_edge` is the active longest-side limit: larger images are scaled
    /// down by WIC while decoding, so the full-size bitmap never exists in RAM.
    pub fn decode(bytes: &[u8], max_edge: u32) -> Result<Pixmap, String> {
        init_com();
        let f = factory()?;
        unsafe {
            let stream: IWICStream = f.CreateStream().map_err(|e| e.to_string())?;
            stream
                .InitializeFromMemory(&bytes[..bytes.len().min(u32::MAX as usize)])
                .map_err(|e| e.to_string())?;
            let decoder = f
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .map_err(|e| e.to_string())?;
            decode_frame(f, decoder, max_edge)
        }
    }

    #[allow(dead_code)]
    pub fn decode_file(path: &std::path::Path) -> Result<Pixmap, String> {
        init_com();
        let f = factory()?;
        unsafe {
            let wide = windows::core::HSTRING::from(path.as_os_str());
            let decoder = f
                .CreateDecoderFromFilename(
                    &wide,
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .map_err(|e| e.to_string())?;
            decode_frame(f, decoder, super::max_edge_limit())
        }
    }

    unsafe fn decode_frame(
        f: IWICImagingFactory,
        decoder: IWICBitmapDecoder,
        max_edge: u32,
    ) -> Result<Pixmap, String> {
        unsafe {
            let frame = decoder.GetFrame(0).map_err(|e| e.to_string())?;
            let conv: IWICFormatConverter = f.CreateFormatConverter().map_err(|e| e.to_string())?;
            // 32bppPBGRA is exactly our premultiplied layout (BGRA byte order).
            conv.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| e.to_string())?;
            let (mut w, mut h) = (0u32, 0u32);
            conv.GetSize(&mut w, &mut h).map_err(|e| e.to_string())?;
            if w == 0 || h == 0 {
                return Err("OS codec returned an empty image".into());
            }
            // Huge images: let the OS scaler shrink them while decoding. The
            // target follows the runtime limit, so the low-memory profile never
            // allocates a full-size bitmap here either.
            let big = w.max(h);
            let max_edge = max_edge.clamp(super::MIN_EDGE, super::MAX_EDGE);
            if big > max_edge {
                let sc = max_edge as f32 / big as f32;
                let tw = (((w as f32) * sc) as u32).max(1);
                let th = (((h as f32) * sc) as u32).max(1);
                let scaler: IWICBitmapScaler = f.CreateBitmapScaler().map_err(|e| e.to_string())?;
                scaler
                    .Initialize(&conv, tw, th, WICBitmapInterpolationModeHighQualityCubic)
                    .map_err(|e| e.to_string())?;
                let mut sw = 0u32;
                let mut sh = 0u32;
                scaler
                    .GetSize(&mut sw, &mut sh)
                    .map_err(|e| e.to_string())?;
                let mut buf = vec![0u8; (sw as usize) * (sh as usize) * 4];
                scaler
                    .CopyPixels(std::ptr::null(), sw * 4, &mut buf)
                    .map_err(|e| e.to_string())?;
                return Ok(Pixmap::from_bgra_premul(sw as usize, sh as usize, &buf));
            }
            let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
            conv.CopyPixels(std::ptr::null(), w * 4, &mut buf)
                .map_err(|e| e.to_string())?;
            let _ = conv.clone().cast::<windows::core::IUnknown>();
            Ok(Pixmap::from_bgra_premul(w as usize, h as usize, &buf))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// The decode limits are process-wide, so tests that change them serialize
    /// on this lock and restore the defaults on drop.
    static LIMITS: Mutex<()> = Mutex::new(());

    struct DefaultLimits;

    impl Drop for DefaultLimits {
        fn drop(&mut self) {
            configure_limits(MAX_EDGE, MAX_PYRAMID_LEVELS);
        }
    }

    fn fresh_limits() -> (MutexGuard<'static, ()>, DefaultLimits) {
        let guard = LIMITS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        configure_limits(MAX_EDGE, MAX_PYRAMID_LEVELS);
        (guard, DefaultLimits)
    }

    // -- helpers -----------------------------------------------------------

    /// Small deterministic pseudo-random generator for test data.
    fn lcg(state: &mut u64) -> u32 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (*state >> 32) as u32
    }

    fn opaque_noise(w: usize, h: usize, seed: u64) -> Pixmap {
        let mut s = seed;
        let px = (0..w * h)
            .map(|_| {
                let v = lcg(&mut s);
                (v & 0xFF) | (((v >> 8) & 0xFF) << 8) | (((v >> 16) & 0xFF) << 16) | 0xFF00_0000
            })
            .collect();
        Pixmap { w, h, px }
    }

    /// Valid premultiplied pixels with varying alpha, including fully opaque
    /// and fully transparent ones so both composite branches are exercised.
    fn alpha_noise(w: usize, h: usize, seed: u64) -> Pixmap {
        let mut s = seed;
        let px = (0..w * h)
            .map(|i| {
                let v = lcg(&mut s);
                let a = match i % 17 {
                    0 => 0u32,
                    1 => 255,
                    _ => (v >> 24) & 0xFF,
                };
                let r = (v & 0xFF) * a / 255;
                let g = ((v >> 8) & 0xFF) * a / 255;
                let b = ((v >> 16) & 0xFF) * a / 255;
                r | (g << 8) | (b << 16) | (a << 24)
            })
            .collect();
        Pixmap { w, h, px }
    }

    /// The original per-pixel float implementation of `sample_into` (baseline
    /// backup), used as the reference for the fixed-point version. It picks the
    /// level with the original floor(log2(1/scale)) rule.
    fn reference_sample(p: &Pyramid, rect: Rect, scale: f32, cw: usize, ch: usize) -> Vec<u32> {
        let lvl = if scale >= 1.0 || scale <= 0.0 {
            0
        } else {
            ((1.0f32 / scale).log2().floor() as i32).clamp(0, p.levels.len() as i32 - 1) as usize
        };
        let level = &p.levels[lvl];
        let fx = level.w as f32 / p.w as f32;
        let fy = level.h as f32 / p.h as f32;
        let mut out = vec![0u32; cw * ch];
        for y in 0..ch {
            let py = rect.y0 + (y as f32 + 0.5) / scale;
            let sv = py * fy - 0.5;
            for x in 0..cw {
                let px = rect.x0 + (x as f32 + 0.5) / scale;
                let su = px * fx - 0.5;
                let (r, g, b, a) =
                    crate::raster::sample_bilinear(&level.px, level.w, level.h, su, sv);
                let k = 1.0 - (a / 255.0);
                let rr = (r + 255.0 * k).clamp(0.0, 255.0) as u32;
                let gg = (g + 255.0 * k).clamp(0.0, 255.0) as u32;
                let bb = (b + 255.0 * k).clamp(0.0, 255.0) as u32;
                out[y * cw + x] = rr | (gg << 8) | (bb << 16) | (255 << 24);
            }
        }
        out
    }

    /// (largest channel difference, mean channel difference) between two buffers.
    fn channel_diff(a: &[u32], b: &[u32]) -> (u32, f64) {
        assert_eq!(a.len(), b.len());
        let mut max = 0u32;
        let mut sum = 0u64;
        for (&x, &y) in a.iter().zip(b) {
            for ch in 0..4 {
                let d = (((x >> (ch * 8)) & 0xFF) as i32 - ((y >> (ch * 8)) & 0xFF) as i32)
                    .unsigned_abs();
                max = max.max(d);
                sum += d as u64;
            }
        }
        (max, sum as f64 / (a.len() * 4).max(1) as f64)
    }

    /// Original scalar halve (baseline backup), for exact differential testing.
    fn scalar_halve(src: &Pixmap) -> Pixmap {
        let nw = (src.w / 2).max(1);
        let nh = (src.h / 2).max(1);
        let mut px = vec![0u32; nw * nh];
        for y in 0..nh {
            let y0 = y * 2;
            let y1 = (y0 + 1).min(src.h - 1);
            for x in 0..nw {
                let x0 = x * 2;
                let x1 = (x0 + 1).min(src.w - 1);
                let p = [
                    src.px[y0 * src.w + x0],
                    src.px[y0 * src.w + x1],
                    src.px[y1 * src.w + x0],
                    src.px[y1 * src.w + x1],
                ];
                let mut out = 0u32;
                for ch in 0..4 {
                    let sh = ch * 8;
                    let sum: u32 = p.iter().map(|v| (v >> sh) & 0xFF).sum();
                    out |= ((sum + 2) / 4) << sh;
                }
                px[y * nw + x] = out;
            }
        }
        Pixmap { w: nw, h: nh, px }
    }

    /// Original float box filter (baseline backup) with u64 accumulators, so it
    /// is a reference for rounding rather than for overflow.
    fn baseline_resize(src: &Pixmap, nw: usize, nh: usize) -> Pixmap {
        let mut px = vec![0u32; nw * nh];
        let sx = src.w as f32 / nw as f32;
        let sy = src.h as f32 / nh as f32;
        for y in 0..nh {
            let y0 = (y as f32 * sy) as usize;
            let y1 = (((y + 1) as f32 * sy).ceil() as usize)
                .min(src.h)
                .max(y0 + 1);
            for x in 0..nw {
                let x0 = (x as f32 * sx) as usize;
                let x1 = (((x + 1) as f32 * sx).ceil() as usize)
                    .min(src.w)
                    .max(x0 + 1);
                let mut acc = [0u64; 4];
                let mut n = 0u64;
                for yy in y0..y1 {
                    for xx in x0..x1 {
                        let p = src.px[yy * src.w + xx];
                        acc[0] += (p & 0xFF) as u64;
                        acc[1] += ((p >> 8) & 0xFF) as u64;
                        acc[2] += ((p >> 16) & 0xFF) as u64;
                        acc[3] += (p >> 24) as u64;
                        n += 1;
                    }
                }
                let n = n.max(1);
                px[y * nw + x] = ((acc[0] / n) as u32)
                    | (((acc[1] / n) as u32) << 8)
                    | (((acc[2] / n) as u32) << 16)
                    | (((acc[3] / n) as u32) << 24);
            }
        }
        Pixmap { w: nw, h: nh, px }
    }

    /// Reference for the integer span rule documented on `resize`.
    fn span_reference_resize(src: &Pixmap, nw: usize, nh: usize) -> Pixmap {
        let mut px = vec![0u32; nw * nh];
        for y in 0..nh {
            let y0 = (y * src.h / nh) as usize;
            let y1 = (((y + 1) * src.h + nh - 1) / nh).min(src.h).max(y0 + 1);
            for x in 0..nw {
                let x0 = (x * src.w / nw) as usize;
                let x1 = (((x + 1) * src.w + nw - 1) / nw).min(src.w).max(x0 + 1);
                let mut acc = [0u64; 4];
                let mut n = 0u64;
                for yy in y0..y1 {
                    for xx in x0..x1 {
                        let p = src.px[yy * src.w + xx];
                        acc[0] += (p & 0xFF) as u64;
                        acc[1] += ((p >> 8) & 0xFF) as u64;
                        acc[2] += ((p >> 16) & 0xFF) as u64;
                        acc[3] += (p >> 24) as u64;
                        n += 1;
                    }
                }
                px[y * nw + x] = ((acc[0] / n) as u32)
                    | (((acc[1] / n) as u32) << 8)
                    | (((acc[2] / n) as u32) << 16)
                    | (((acc[3] / n) as u32) << 24);
            }
        }
        Pixmap { w: nw, h: nh, px }
    }

    // -- runtime limits ----------------------------------------------------

    #[test]
    fn limits_are_clamped_to_supported_ranges() {
        let (_guard, _restore) = fresh_limits();
        assert_eq!(
            (max_edge_limit(), pyramid_level_limit()),
            (MAX_EDGE, MAX_PYRAMID_LEVELS)
        );
        assert!(!is_low_memory());
        assert_eq!((cache_page_limit(false), cache_page_limit(true)), (4, 6));

        // Zero / tiny values fall back to the smallest supported limits.
        configure_limits(0, 0);
        assert_eq!(
            (max_edge_limit(), pyramid_level_limit()),
            (MIN_EDGE, MIN_PYRAMID_LEVELS)
        );
        configure_limits(1, 1);
        assert_eq!(
            (max_edge_limit(), pyramid_level_limit()),
            (MIN_EDGE, MIN_PYRAMID_LEVELS)
        );

        // Huge values cannot exceed the defaults.
        configure_limits(u32::MAX, usize::MAX);
        assert_eq!(
            (max_edge_limit(), pyramid_level_limit()),
            (MAX_EDGE, MAX_PYRAMID_LEVELS)
        );

        // Low-memory profile.
        configure_limits(LOW_MEMORY_MAX_EDGE, LOW_MEMORY_PYRAMID_LEVELS);
        assert_eq!((max_edge_limit(), pyramid_level_limit()), (4096, 8));
        assert!(is_low_memory());
        assert_eq!((cache_page_limit(false), cache_page_limit(true)), (2, 3));

        // Either limit below its default selects the smaller caches.
        configure_limits(MAX_EDGE, 8);
        assert!(is_low_memory());
        assert_eq!((cache_page_limit(false), cache_page_limit(true)), (2, 3));
        configure_limits(4096, MAX_PYRAMID_LEVELS);
        assert!(is_low_memory());
        assert_eq!((cache_page_limit(false), cache_page_limit(true)), (2, 3));
    }

    #[test]
    fn limit_edge_caps_the_longer_side_and_keeps_aspect() {
        let big = Pixmap {
            w: 2000,
            h: 1000,
            px: vec![0xFFFF_FFFF; 2000 * 1000],
        };
        let small = limit_edge(big, 512);
        assert_eq!((small.w, small.h), (512, 256));
        assert!(small.px.iter().all(|&p| p == 0xFFFF_FFFF));

        let tall = Pixmap {
            w: 1000,
            h: 2000,
            px: vec![0; 1000 * 2000],
        };
        let small = limit_edge(tall, 512);
        assert_eq!((small.w, small.h), (256, 512));

        // A very thin strip keeps at least one pixel on the short side.
        let strip = Pixmap {
            w: 5000,
            h: 3,
            px: vec![0; 5000 * 3],
        };
        let small = limit_edge(strip, 512);
        assert_eq!((small.w, small.h), (512, 1));

        // Images within the limit are returned untouched.
        let ok = Pixmap {
            w: 4096,
            h: 10,
            px: vec![0; 4096 * 10],
        };
        let same = limit_edge(ok, 4096);
        assert_eq!((same.w, same.h), (4096, 10));
        let over = limit_edge(
            Pixmap {
                w: 4097,
                h: 10,
                px: vec![0; 4097 * 10],
            },
            4096,
        );
        assert_eq!((over.w, over.h), (4096, 10));
    }

    #[test]
    fn decode_respects_low_memory_edge_limit() {
        use image::ImageEncoder;

        let (_guard, _restore) = fresh_limits();
        // A wide 5000 x 64 PNG: within the default limit, over the low-memory one.
        let (w, h) = (5000u32, 64u32);
        let rgba = vec![255u8; (w * h * 4) as usize];
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&rgba, w, h, image::ExtendedColorType::Rgba8)
            .unwrap();
        assert_eq!(probe_size(&png), Some((w, h)));

        // Default profile keeps full resolution below 8192.
        let full = decode_bytes(&png).unwrap();
        assert_eq!((full.w, full.h), (5000, 64));
        assert!(
            full.px.iter().all(|&p| p == 0xFFFF_FFFF),
            "opaque white stays white"
        );

        // Low-memory profile: decoded pixels are capped at 4096 on the long side.
        configure_limits(LOW_MEMORY_MAX_EDGE, LOW_MEMORY_PYRAMID_LEVELS);
        let small = decode_bytes(&png).unwrap();
        assert_eq!((small.w, small.h), (4096, 52));
        assert!(small.px.iter().all(|&p| p == 0xFFFF_FFFF));
        // The extension-hinted path applies the same active limit.
        let hinted = decode_bytes_hinted(&png, "png").unwrap();
        assert_eq!((hinted.w, hinted.h), (4096, 52));
        // A pyramid built afterwards stays within the configured depth.
        let pyr = Pyramid::new(full);
        assert!(pyr.levels.len() <= LOW_MEMORY_PYRAMID_LEVELS);
        // The header probe still reports the file's real size.
        assert_eq!(probe_size(&png), Some((w, h)));
    }

    // -- pyramid structure -------------------------------------------------

    #[test]
    fn pyramid_covers_panorama_and_tall_strips() {
        let _lim = fresh_limits();
        let dims = |p: &Pyramid| -> Vec<(u32, u32)> {
            p.levels.iter().map(|l| (l.w as u32, l.h as u32)).collect()
        };
        let filled = |w: usize, h: usize| Pixmap {
            w,
            h,
            px: vec![0; w * h],
        };

        // 4000 x 120 banner: the old "either side <= 160" rule stopped at level 0.
        let pano = Pyramid::new(filled(4000, 120));
        assert_eq!(
            dims(&pano),
            vec![
                (4000, 120),
                (2000, 60),
                (1000, 30),
                (500, 15),
                (250, 7),
                (125, 3)
            ]
        );
        assert_eq!((pano.w, pano.h), (4000, 120));

        // Tall strip: the 160 px rule must look at the longer side, not either side.
        let tall = Pyramid::new(filled(120, 4000));
        assert_eq!(
            dims(&tall),
            vec![
                (120, 4000),
                (60, 2000),
                (30, 1000),
                (15, 500),
                (7, 250),
                (3, 125)
            ]
        );

        // Ordinary portrait page: unchanged from the old behaviour.
        let page = Pyramid::new(filled(1000, 800));
        assert_eq!(
            dims(&page),
            vec![(1000, 800), (500, 400), (250, 200), (125, 100)]
        );

        // A one-pixel side cannot halve: stop instead of repeating dimensions.
        let strip = Pyramid::new(filled(4000, 3));
        assert_eq!(dims(&strip), vec![(4000, 3), (2000, 1)]);
        let strip = Pyramid::new(filled(4000, 2));
        assert_eq!(dims(&strip), vec![(4000, 2), (2000, 1)]);

        // Tiny, flat and empty inputs yield just the base level.
        for (w, h) in [(1usize, 1usize), (1, 500), (500, 1), (160, 160), (0, 0)] {
            let p = Pyramid::new(filled(w, h));
            assert_eq!(p.levels.len(), 1, "{w}x{h}");
        }

        // Every level is a proper halving, non-empty, and correctly sized.
        for p in [&pano, &tall, &page, &strip] {
            for l in &p.levels {
                assert!(l.w >= 1 && l.h >= 1 && l.px.len() == l.w * l.h);
            }
            for pair in p.levels.windows(2) {
                assert_eq!(pair[1].w, (pair[0].w / 2).max(1));
                assert_eq!(pair[1].h, (pair[0].h / 2).max(1));
            }
        }
    }

    #[test]
    fn pyramid_respects_configured_level_cap() {
        let _lim = fresh_limits();
        let pm = || Pixmap {
            w: 1024,
            h: 512,
            px: vec![0; 1024 * 512],
        };
        // Uncapped: 1024x512, 512x256, 256x128, 128x64 (longer side <= 160 stops).
        assert_eq!(Pyramid::new(pm()).levels.len(), 4);
        for cap in [MIN_PYRAMID_LEVELS, 3, 4, 5, 8, MAX_PYRAMID_LEVELS] {
            configure_limits(MAX_EDGE, cap);
            let p = Pyramid::new(pm());
            assert_eq!(p.levels.len(), cap.min(4), "cap {cap}");
            assert!(p.levels.len() <= pyramid_level_limit());
        }
        // Out-of-range caps are clamped, so depth is always bounded.
        configure_limits(MAX_EDGE, 0);
        assert_eq!(pyramid_level_limit(), MIN_PYRAMID_LEVELS);
        assert_eq!(Pyramid::new(pm()).levels.len(), 2);
        configure_limits(MAX_EDGE, 1000);
        assert_eq!(pyramid_level_limit(), MAX_PYRAMID_LEVELS);

        // A panorama chain is truncated cleanly at the configured depth.
        configure_limits(MAX_EDGE, 3);
        let pano = Pyramid::new(Pixmap {
            w: 4000,
            h: 120,
            px: vec![0; 4000 * 120],
        });
        assert_eq!(
            pano.levels.iter().map(|l| (l.w, l.h)).collect::<Vec<_>>(),
            vec![(4000, 120), (2000, 60), (1000, 30)]
        );
    }

    #[test]
    fn level_for_picks_the_finest_sufficient_mip() {
        let _lim = fresh_limits();
        let p = Pyramid::new(Pixmap {
            w: 1000,
            h: 800,
            px: vec![0; 1000 * 800],
        });
        assert_eq!(p.levels.len(), 4);
        let cases: &[(f32, usize)] = &[
            (2.0, 0),
            (1.0, 0),
            (0.9999, 0),
            (0.75, 0),
            (0.5001, 0),
            (0.5, 1),
            (0.3, 1),
            (0.26, 1),
            (0.25, 2),
            (0.24, 2),
            (0.13, 2),
            (0.125, 3),
            (0.1, 3),
            (0.01, 3),
            (0.0, 0),
            (-1.0, 0),
            (f32::NAN, 0),
            (f32::INFINITY, 0),
            (f32::NEG_INFINITY, 0),
        ];
        for &(scale, want) in cases {
            assert_eq!(p.level_for(scale), want, "scale {scale}");
        }
    }

    // -- sampling ----------------------------------------------------------

    #[test]
    fn sample_into_at_100_percent_is_a_pixel_exact_copy() {
        let _lim = fresh_limits();
        let (w, h) = (64usize, 48usize);
        let src = opaque_noise(w, h, 42);
        let p = Pyramid::new(src.clone());
        let mut canvas = Canvas::new(w, h, [0, 0, 0, 0]);
        p.sample_into(&mut canvas, Rect::new(0.0, 0.0, w as f32, h as f32), 1.0);
        assert_eq!(canvas.px, src.px, "1:1 opaque sampling must be bit-exact");

        // Partial rectangle aligned to whole pixels: exact sub-image.
        let mut canvas = Canvas::new(30, 20, [0, 0, 0, 0]);
        p.sample_into(&mut canvas, Rect::new(10.0, 7.0, 40.0, 27.0), 1.0);
        for y in 0..20 {
            for x in 0..30 {
                assert_eq!(
                    canvas.px[y * 30 + x],
                    src.px[(y + 7) * w + x + 10],
                    "at {x},{y}"
                );
            }
        }

        // Transparent source pixels are flattened over white, opaque pass through.
        let mut small = Pixmap {
            w: 4,
            h: 1,
            px: vec![0; 4],
        };
        small.px[0] = 51 | (0 << 8) | (0 << 16) | (102 << 24); // premultiplied 40% red
        small.px[1] = 0; // fully transparent
        small.px[2] = 0xFFFF_FFFF; // opaque white
        small.px[3] = 10 | (20 << 8) | (30 << 16) | (255 << 24); // opaque colour
        let p = Pyramid::new(small);
        let mut canvas = Canvas::new(4, 1, [0, 0, 0, 0]);
        p.sample_into(&mut canvas, Rect::new(0.0, 0.0, 4.0, 1.0), 1.0);
        assert_eq!(
            canvas.px[0],
            204 | (153 << 8) | (153 << 16) | (255 << 24),
            "40% red over white"
        );
        assert_eq!(canvas.px[1], 0xFFFF_FFFF, "transparent -> white paper");
        assert_eq!(canvas.px[2], 0xFFFF_FFFF);
        assert_eq!(canvas.px[3], 10 | (20 << 8) | (30 << 16) | (255 << 24));
    }

    #[test]
    fn sample_into_matches_reference_bilinear_filter() {
        let _lim = fresh_limits();
        // (scale, rectangle kind): 0 full page, 1 inset, 2 bottom-right corner,
        // 3 out of page on all sides, 4 past the right/bottom edges.
        let cases: &[(f32, u8)] = &[
            (0.07, 0),
            (0.1, 0),
            (0.25, 0),
            (0.333, 1),
            (0.5, 0),
            (0.5, 1),
            (0.77, 2),
            (0.999, 1),
            (1.0, 0),
            (1.0, 1),
            (1.0, 2),
            (1.37, 2),
            (2.0, 3),
            (3.3, 1),
            (8.0, 2),
            (0.2, 3),
            (1.0, 3),
            (2.5, 4),
        ];
        for (label, img) in [
            ("opaque 300x200", opaque_noise(300, 200, 0x1111_2222)),
            ("transparent 150x93", alpha_noise(150, 93, 0x3333_4444)),
            ("opaque panorama 600x37", opaque_noise(600, 37, 0x5555_6666)),
        ] {
            let (w, h) = (img.w as f32, img.h as f32);
            let p = Pyramid::new(img);
            let mut worst = 0u32;
            let mut worst_mean = 0.0f64;
            let mut pixels = 0usize;
            for &(scale, kind) in cases {
                let rect = match kind {
                    0 => Rect::new(0.0, 0.0, w, h),
                    1 => Rect::new(w * 0.17, h * 0.11, w * 0.63, h * 0.58),
                    2 => Rect::new(w - 83.0, h - 61.0, w - 3.0, h - 2.0),
                    3 => Rect::new(-23.0, -17.0, w + 19.0, h + 11.0),
                    _ => Rect::new(w - 29.0, h - 23.0, w + 31.0, h + 17.0),
                };
                let cw = ((rect.width() * scale).round() as usize).max(1);
                let ch = ((rect.height() * scale).round() as usize).max(1);
                let mut canvas = Canvas::new(cw, ch, [0, 0, 0, 0]);
                p.sample_into(&mut canvas, rect, scale);
                let want = reference_sample(&p, rect, scale, cw, ch);
                let (max, mean) = channel_diff(&canvas.px, &want);
                worst = worst.max(max);
                worst_mean = worst_mean.max(mean);
                pixels += cw * ch;
                assert!(
                    canvas.px.iter().all(|&v| v >> 24 == 255),
                    "{label} scale {scale}: output must be opaque"
                );
                // Transparent pixels composited over white cannot be pure black
                // unless the source was dark there; opaque output alpha is
                // cheap to verify and done above.
                // Fixed-point bilinear rounds twice (horizontal, then vertical)
                // with 1/256 weights: at most two 8-bit steps per interpolated
                // channel from the exact float filter. Compositing over white
                // adds colour and alpha, so a semi-transparent pixel can differ
                // by up to ~3/255 (about 1%), far below what is visible.
                // Opaque pixels never exceed 2/255 (checked below).
                let limit = if label.starts_with("opaque") { 2 } else { 3 };
                assert!(
                    max <= limit,
                    "{label} scale {scale}: max channel error {max} exceeds {limit} LSB"
                );
                assert!(
                    mean < 1.0,
                    "{label} scale {scale}: mean channel error {mean:.3} too high"
                );
            }
            println!("sample_into vs original float filter [{label}]: {pixels} px, worst channel diff {worst} LSB, worst mean {worst_mean:.3} LSB");
        }
    }

    #[test]
    fn sample_into_clamps_out_of_page_samples_to_edge_texels() {
        let _lim = fresh_limits();
        // 6x4 image where every pixel encodes its own coordinates.
        let (w, h) = (6usize, 4usize);
        let mut px = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                px[y * w + x] =
                    (10 + x as u32 * 20) | ((20 + y as u32 * 30) << 8) | (200 << 16) | 0xFF00_0000;
            }
        }
        let p = Pyramid::new(Pixmap { w, h, px });
        // Sample a 10x8 canvas covering page rect (-2,-2)..(8,6) at scale 1.0.
        let mut canvas = Canvas::new(10, 8, [0, 0, 0, 0]);
        p.sample_into(&mut canvas, Rect::new(-2.0, -2.0, 8.0, 6.0), 1.0);
        for y in 0..8 {
            for x in 0..10 {
                let sx = (x as i32 - 2).clamp(0, w as i32 - 1) as usize;
                let sy = (y as i32 - 2).clamp(0, h as i32 - 1) as usize;
                assert_eq!(
                    canvas.px[y * 10 + x],
                    p.levels[0].px[sy * w + sx],
                    "out-of-page sample at {x},{y}"
                );
            }
        }
        // Invalid inputs leave the canvas untouched instead of panicking or
        // painting NaNs.
        let before = canvas.px.clone();
        for &(rect, scale) in &[
            (Rect::new(0.0, 0.0, 6.0, 4.0), 0.0f32),
            (Rect::new(0.0, 0.0, 6.0, 4.0), -2.0f32),
            (Rect::new(0.0, 0.0, 6.0, 4.0), f32::NAN),
            (Rect::new(0.0, 0.0, 6.0, 4.0), f32::INFINITY),
            (Rect::new(f32::NAN, 0.0, 6.0, 4.0), 1.0f32),
            (Rect::new(0.0, 0.0, f32::INFINITY, 4.0), 1.0f32),
        ] {
            p.sample_into(&mut canvas, rect, scale);
            assert_eq!(
                canvas.px, before,
                "invalid sample request must be ignored (scale {scale})"
            );
        }
    }

    #[test]
    fn zoomed_out_panorama_uses_a_mip_level_instead_of_aliasing() {
        let _lim = fresh_limits();
        // 4096 x 64 one-pixel checkerboard: only a real mip chain turns this
        // into an even grey at 3% zoom. The old pyramid stopped at level 0 for
        // anything with a side <= 160 px, so this sampled the full-size checker
        // and aliased into saturated black/white blocks.
        let (w, h) = (4096usize, 64usize);
        let mut px = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                px[y * w + x] = if (x + y) % 2 == 0 {
                    0xFF00_0000
                } else {
                    0xFFFF_FFFF
                };
            }
        }
        let p = Pyramid::new(Pixmap { w, h, px });
        assert_eq!(p.levels.len(), 6);
        let mut canvas = Canvas::new(123, 2, [0, 0, 0, 0]);
        p.sample_into(&mut canvas, Rect::new(0.0, 0.0, 4096.0, 64.0), 0.03);
        for (i, &v) in canvas.px.iter().enumerate() {
            assert_eq!(v >> 24, 255);
            for ch in 0..3 {
                let c = ((v >> (ch * 8)) & 0xFF) as i32;
                assert!(
                    (124..=131).contains(&c),
                    "pixel {i} channel {ch} = {c}, expected averaged grey ~128"
                );
            }
        }
    }

    #[test]
    fn transparent_bilinear_between_alpha_and_opaque_blends_over_white() {
        let _lim = fresh_limits();
        // 2x1: premultiplied 40% red next to opaque white. Sampling between
        // their centres (at x = 0.5 in texel space -> fx = 0.5 means destination
        // pixel centre lands halfway) must give the premultiplied average
        // composited over white.
        // Build a 2x2 image whose top row is [40% red, opaque white].
        let a = 102u32;
        let red = (51u32) | (0 << 8) | (0 << 16) | (a << 24);
        let white = 0xFFFF_FFFFu32;
        let p = Pyramid::new(Pixmap {
            w: 2,
            h: 2,
            px: vec![red, white, red, white],
        });
        // At scale 0.5 with rect 0..2 the destination is 1 px wide, its centre
        // maps to page x = 1.0 -> texel 0.5: halfway between texel 0 and 1.
        let mut canvas = Canvas::new(1, 1, [0, 0, 0, 0]);
        p.sample_into(&mut canvas, Rect::new(0.0, 0.0, 2.0, 2.0), 0.5);
        let want = reference_sample(&p, Rect::new(0.0, 0.0, 2.0, 2.0), 0.5, 1, 1)[0];
        let (max, _) = channel_diff(&canvas.px, &[want]);
        assert!(
            max <= 2,
            "transparent blend differs from reference by {max}"
        );
        // Explicit expectation: premultiplied average = (25.5+127.5, 127.5, 127.5, 178.5)
        // -> over white: (25.5+127.5+76.5, 127.5+76.5, ...) = (229.5, 204, 204).
        let (r, g, b) = (
            canvas.px[0] & 0xFF,
            (canvas.px[0] >> 8) & 0xFF,
            (canvas.px[0] >> 16) & 0xFF,
        );
        assert!(
            (r as i32 - 230).abs() <= 2
                && (g as i32 - 204).abs() <= 2
                && (b as i32 - 204).abs() <= 2,
            "got rgb {r},{g},{b}"
        );
        assert_eq!(canvas.px[0] >> 24, 255);
    }

    // -- pyramid filter primitives ----------------------------------------

    #[test]
    fn halve_matches_the_scalar_box_filter_exactly() {
        for &(w, h) in &[
            (2usize, 2usize),
            (3, 2),
            (2, 3),
            (5, 3),
            (3, 5),
            (17, 16),
            (64, 33),
            (31, 64),
            (128, 96),
        ] {
            for seed in [1u64, 2, 3] {
                // Arbitrary bytes (not necessarily valid premultiplied pixels):
                // the averaging must still be a pure per-channel operation.
                let mut s = seed;
                let src = Pixmap {
                    w,
                    h,
                    px: (0..w * h).map(|_| lcg(&mut s)).collect(),
                };
                let got = halve(&src);
                let want = scalar_halve(&src);
                assert_eq!((got.w, got.h), (want.w, want.h), "{w}x{h}");
                assert_eq!(got.px, want.px, "{w}x{h} seed {seed}");
            }
        }
    }

    #[test]
    fn resize_matches_the_baseline_box_filter_for_exact_ratios() {
        // Integer ratios (down and up) make the float and integer span
        // calculations agree exactly, so results must be identical.
        for &(sw, sh, nw, nh) in &[
            (64usize, 48usize, 32usize, 24usize),
            (64, 48, 16, 12),
            (80, 40, 20, 10),
            (90, 30, 30, 10),
            (16, 16, 32, 32),
            (16, 16, 64, 64),
            (32, 8, 64, 8),
            (21, 14, 63, 42),
            (10, 10, 10, 10),
        ] {
            let mut s = 0xC0FF_EE00 + sw as u64 * 3 + sh as u64;
            let src = Pixmap {
                w: sw,
                h: sh,
                px: (0..sw * sh).map(|_| lcg(&mut s)).collect(),
            };
            let got = resize(src.clone(), nw as u32, nh as u32);
            let want = baseline_resize(&src, nw, nh);
            assert_eq!((got.w, got.h), (nw, nh));
            assert_eq!(got.px, want.px, "{sw}x{sh} -> {nw}x{nh}");
        }
    }

    #[test]
    fn resize_matches_integer_span_reference_for_arbitrary_ratios() {
        for &(sw, sh, nw, nh) in &[
            (100usize, 70usize, 37usize, 26usize),
            (100, 70, 33, 91),
            (13, 7, 40, 23),
            (7, 5, 3, 2),
            (50, 50, 17, 49),
            (50, 50, 50, 25),
            (50, 50, 25, 50),
        ] {
            let mut s = 0xDEAD_BEEF + sw as u64;
            let src = Pixmap {
                w: sw,
                h: sh,
                px: (0..sw * sh).map(|_| lcg(&mut s)).collect(),
            };
            let got = resize(src.clone(), nw as u32, nh as u32);
            let want = span_reference_resize(&src, nw, nh);
            assert_eq!((got.w, got.h), (nw, nh));
            assert_eq!(got.px, want.px, "{sw}x{sh} -> {nw}x{nh}");
        }
    }

    #[test]
    fn resize_handles_constant_images_empty_sources_and_large_averages() {
        // Constant colours survive any box average exactly.
        for &c in &[0u32, 0xFFFF_FFFF, 0xFF12_3456, 0x80FF_8040] {
            let src = Pixmap {
                w: 23,
                h: 19,
                px: vec![c; 23 * 19],
            };
            for &(nw, nh) in &[(1u32, 1u32), (7, 5), (46, 38), (23, 19), (100, 3)] {
                let got = resize(src.clone(), nw, nh);
                assert_eq!((got.w, got.h), (nw as usize, nh as usize));
                assert!(
                    got.px.iter().all(|&p| p == c),
                    "constant {c:#x} -> {nw}x{nh}"
                );
            }
        }
        // Degenerate empty source: no panic, requested shape, zeroed pixels.
        let empty = Pixmap {
            w: 0,
            h: 0,
            px: Vec::new(),
        };
        let got = resize(empty, 4, 3);
        assert_eq!((got.w, got.h, got.px.len()), (4, 3, 12));
        assert!(got.px.iter().all(|&p| p == 0));
        // A short pixel buffer is treated as empty rather than read out of bounds.
        let short = Pixmap {
            w: 8,
            h: 8,
            px: vec![0xFFFF_FFFF; 3],
        };
        let got = resize(short, 2, 2);
        assert_eq!(got.px.len(), 4);

        // Regression: a destination pixel averaging more than 16,843,009
        // source pixels overflowed the old u32 accumulators and wrapped white
        // to a dark colour. 4105 x 4105 = 16,851,025 pixels into 1 x 1.
        let (w, h) = (4105usize, 4105usize);
        let src = Pixmap {
            w,
            h,
            px: vec![0xFFFF_FFFF; w * h],
        };
        let got = resize(src, 1, 1);
        assert_eq!(got.px, vec![0xFFFF_FFFF]);
    }

    // -- performance smoke tests (run with --nocapture) --------------------

    fn ms_per(iterations: usize, elapsed: std::time::Duration) -> f64 {
        elapsed.as_secs_f64() * 1e3 / iterations.max(1) as f64
    }

    #[test]
    fn perf_sample_into_tiles() {
        let _lim = fresh_limits();
        let (w, h) = (2048usize, 2048usize);
        // Fully opaque "scan": the common case for raster pages.
        let mut s = 0x0123_4567_89AB_CDEFu64;
        let px: Vec<u32> = (0..w * h)
            .map(|i| {
                let v = lcg(&mut s);
                // Mix in some spatial structure so values are not pure noise.
                let x = i % w;
                let y = i / w;
                let base = ((x * 3 + y * 5) & 0xFF) as u32;
                ((v & 0xFF) ^ base)
                    | (((v >> 8) & 0xFF) << 8)
                    | (((v >> 16) & 0xFF) << 16)
                    | 0xFF00_0000
            })
            .collect();
        let build = std::time::Instant::now();
        let pyramid = Pyramid::new(Pixmap { w, h, px });
        println!(
            "perf Pyramid::new 2048x2048: {:.2} ms ({} levels)",
            build.elapsed().as_secs_f64() * 1e3,
            pyramid.levels.len()
        );
        let tiles = 16usize;
        for &(scale, label) in &[
            (0.31f32, "31% (mip 1)"),
            (0.5, "50% (mip 1)"),
            (1.0, "100% (copy path)"),
            (1.5, "150% (bilinear)"),
            (3.0, "300% (bilinear)"),
        ] {
            // A visible tile in the middle of a 2048 px page.
            let dev0 = 300.0f32; // top-left of the tile in device pixels
            let rect = Rect::new(
                dev0 / scale,
                dev0 / scale,
                (dev0 + 256.0) / scale,
                (dev0 + 256.0) / scale,
            );
            let mut canvas = Canvas::new(256, 256, [255, 255, 255, 255]);
            pyramid.sample_into(&mut canvas, rect, scale); // warm-up
            let t0 = std::time::Instant::now();
            let mut sink = 0u64;
            for _ in 0..tiles {
                pyramid.sample_into(&mut canvas, rect, scale);
                sink =
                    sink.wrapping_add(canvas.px[0] as u64) ^ canvas.px[canvas.px.len() - 1] as u64;
            }
            let dt = t0.elapsed();
            let ns = dt.as_secs_f64() * 1e9 / (tiles * 256 * 256) as f64;
            println!("perf sample_into {label}: {:.3} ms / 256x256 tile, {ns:.2} ns/px, {:.1} Mpixel/s (sink {sink:x})", ms_per(tiles, dt), (tiles * 256 * 256) as f64 / dt.as_secs_f64() / 1e6);
        }
        // Same tile through the original float filter, for an in-process
        // before/after reference (slower by design; only one tile is timed).
        let scale = 1.5f32;
        let rect = Rect::new(200.0, 200.0, 200.0 + 256.0 / scale, 200.0 + 256.0 / scale);
        let t0 = std::time::Instant::now();
        let reference = reference_sample(&pyramid, rect, scale, 256, 256);
        let dt = t0.elapsed();
        let mut canvas = Canvas::new(256, 256, [255, 255, 255, 255]);
        pyramid.sample_into(&mut canvas, rect, scale);
        let (max, mean) = channel_diff(&canvas.px, &reference);
        println!("perf sample_into ORIGINAL float reference 150%: {:.3} ms / tile, {:.2} ns/px (diff max {max} LSB, mean {mean:.3})", ms_per(1, dt), dt.as_secs_f64() * 1e9 / 65536.0);
    }

    #[test]
    fn perf_pyramid_primitives() {
        let _lim = fresh_limits();
        let (w, h) = (2048usize, 2048usize);
        let mut s = 7u64;
        let src = Pixmap {
            w,
            h,
            px: (0..w * h).map(|_| lcg(&mut s)).collect(),
        };
        let iters = 4usize;

        let t0 = std::time::Instant::now();
        let mut sink = 0u64;
        for _ in 0..iters {
            sink ^= halve(&src).px[0] as u64;
        }
        let new_halve = ms_per(iters, t0.elapsed());
        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            sink ^= scalar_halve(&src).px[0] as u64;
        }
        let old_halve = ms_per(iters, t0.elapsed());
        println!("perf halve 2048x2048: new {new_halve:.2} ms, baseline scalar {old_halve:.2} ms ({:.2}x), sink {sink:x}", old_halve / new_halve);

        let (nw, nh) = (1024u32, 1024u32);
        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            sink ^= resize(src.clone(), nw, nh).px[0] as u64;
        }
        let new_resize = ms_per(iters, t0.elapsed());
        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            sink ^= baseline_resize(&src, nw as usize, nh as usize).px[0] as u64;
        }
        let old_resize = ms_per(iters, t0.elapsed());
        println!("perf resize 2048x2048 -> 1024x1024: new {new_resize:.2} ms, baseline float {old_resize:.2} ms ({:.2}x), sink {sink:x}", old_resize / new_resize);
    }
}
