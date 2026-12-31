//! Ketab's mark: a rounded tile holding an open book with an amber ribbon.
//!
//! The same geometry is used for the vector mark in the toolbar and for the
//! window/taskbar icon, so the two can never drift apart. Everything is defined
//! in a unit square and scaled, which keeps it crisp at any size.

use eframe::egui;

const INK: [u8; 3] = [26, 32, 58];
const PAPER: [u8; 3] = [246, 241, 232];
const RIBBON: [u8; 3] = [228, 164, 62];

/// A filled shape in unit coordinates.
enum Layer {
    /// x0, y0, x1, y1, corner radius
    Rounded(f32, f32, f32, f32, f32),
    /// Convex polygon, points in order
    Poly(&'static [(f32, f32)]),
}

const LAYERS: &[(Layer, [u8; 3])] = &[
    (Layer::Rounded(0.0, 0.0, 1.0, 1.0, 0.22), INK),
    // Two pages of an open book, inner edge taller than the outer edge.
    (
        Layer::Poly(&[(0.155, 0.295), (0.47, 0.235), (0.47, 0.785), (0.155, 0.725)]),
        PAPER,
    ),
    (
        Layer::Poly(&[(0.53, 0.235), (0.845, 0.295), (0.845, 0.725), (0.53, 0.785)]),
        PAPER,
    ),
    // Ribbon with the classic notch, split into two convex halves.
    (
        Layer::Poly(&[(0.435, 0.215), (0.5, 0.215), (0.5, 0.46), (0.435, 0.525)]),
        RIBBON,
    ),
    (
        Layer::Poly(&[(0.5, 0.215), (0.565, 0.215), (0.565, 0.525), (0.5, 0.46)]),
        RIBBON,
    ),
];

fn color(c: [u8; 3]) -> egui::Color32 {
    egui::Color32::from_rgb(c[0], c[1], c[2])
}

/// Draw the mark inside a square `rect`, scaled to its smaller side.
pub fn paint(painter: &egui::Painter, rect: egui::Rect) {
    let s = rect.width().min(rect.height());
    if s <= 1.0 {
        return;
    }
    let o = egui::pos2(rect.center().x - s * 0.5, rect.center().y - s * 0.5);
    let p = |x: f32, y: f32| egui::pos2(o.x + x * s, o.y + y * s);
    for (layer, rgb) in LAYERS {
        match layer {
            Layer::Rounded(x0, y0, x1, y1, r) => {
                let rect = egui::Rect::from_min_max(p(*x0, *y0), p(*x1, *y1));
                painter.rect_filled(rect, s * *r, color(*rgb));
            }
            Layer::Poly(points) => {
                let pts: Vec<egui::Pos2> = points.iter().map(|&(x, y)| p(x, y)).collect();
                painter.add(egui::Shape::convex_polygon(
                    pts,
                    color(*rgb),
                    egui::Stroke::NONE,
                ));
            }
        }
    }
}

/// Sub-samples per axis used to rasterize the mark. 4x4 gives 17 coverage
/// levels, which keeps the rounded corners smooth even at 16 px.
const SUPERSAMPLE: u32 = 4;

/// Rasterize the mark for the window icon (`size` x `size`, RGBA8).
///
/// Each pixel is sampled `SUPERSAMPLE`^2 times without needing a font or an
/// image dependency. The output is straight (non-premultiplied) RGBA:
///
/// * `RGB` is the average colour of the covered samples only, so a pale edge
///   over a transparent background keeps its true colour instead of being
///   darkened by its partial coverage.
/// * `A` is the fraction of samples that were covered.
/// * A fully transparent pixel is left at `[0, 0, 0, 0]`.
pub fn icon(size: u32) -> egui::IconData {
    let size = size.clamp(8, 512);
    let n = size as usize;
    let sub = SUPERSAMPLE as usize;
    let total = (sub * sub) as u32;
    let mut rgba = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            // Sums are taken over covered samples only. Keeping them as
            // integers lets the divisions below round to nearest exactly.
            let mut sum = [0u32; 3];
            let mut covered = 0u32;
            for sy in 0..sub {
                for sx in 0..sub {
                    let u = (x as f32 + (sx as f32 + 0.5) / sub as f32) / n as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / sub as f32) / n as f32;
                    if let Some(c) = sample(u, v) {
                        sum[0] += c[0] as u32;
                        sum[1] += c[1] as u32;
                        sum[2] += c[2] as u32;
                        covered += 1;
                    }
                }
            }
            if covered == 0 {
                continue; // transparent: RGBA stays zero
            }
            let i = (y * n + x) * 4;
            // Straight colour: divide by the covered sample count, not by the
            // total sample count. (Dividing by the total would premultiply the
            // colour by coverage while alpha still reported straight coverage.)
            let straight = |s: u32| ((s + covered / 2) / covered) as u8;
            rgba[i] = straight(sum[0]);
            rgba[i + 1] = straight(sum[1]);
            rgba[i + 2] = straight(sum[2]);
            // Coverage -> alpha, rounded to nearest. Full coverage yields
            // exactly 255; every partially covered pixel yields 1..=254.
            rgba[i + 3] = ((covered * 255 + total / 2) / total) as u8;
        }
    }
    egui::IconData {
        rgba,
        width: n as u32,
        height: n as u32,
    }
}

/// Colour of the topmost layer covering a unit-space point.
fn sample(u: f32, v: f32) -> Option<[u8; 3]> {
    let mut hit = None;
    for (layer, rgb) in LAYERS {
        let inside = match layer {
            Layer::Rounded(x0, y0, x1, y1, r) => {
                let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
                let hw = (x1 - x0) * 0.5;
                let hh = (y1 - y0) * 0.5;
                // Distance past the inner (radius-inset) box on each axis.
                let qx = (u - cx).abs() - (hw - r);
                let qy = (v - cy).abs() - (hh - r);
                match (qx <= 0.0, qy <= 0.0) {
                    (true, true) => true,
                    (true, false) => qy <= *r,
                    (false, true) => qx <= *r,
                    (false, false) => (qx * qx + qy * qy).sqrt() <= *r,
                }
            }
            Layer::Poly(points) => in_convex(points, u, v),
        };
        if inside {
            hit = Some(*rgb);
        }
    }
    hit
}

fn in_convex(points: &[(f32, f32)], u: f32, v: f32) -> bool {
    let n = points.len();
    if n < 3 {
        return false;
    }
    let mut sign = 0.0f32;
    for i in 0..n {
        let (ax, ay) = points[i];
        let (bx, by) = points[(i + 1) % n];
        let cross = (bx - ax) * (v - ay) - (by - ay) * (u - ax);
        if cross.abs() < 1e-9 {
            continue;
        }
        if sign == 0.0 {
            sign = cross.signum();
        } else if cross.signum() != sign {
            return false;
        }
    }
    true
}

/// A Windows `.ico` containing several sizes, built from [`icon`].
///
/// Icons are stored as bottom-up 32-bit BGRA DIBs with a 1-bit AND mask, which
/// every Windows version understands (no PNG-in-ICO needed).
pub fn ico_bytes(sizes: &[u32]) -> Vec<u8> {
    let mut images: Vec<(u32, Vec<u8>)> = Vec::new();
    for &s in sizes {
        let data = icon(s);
        let n = data.width as usize;
        let row = n * 4;
        let mask_row = n.div_ceil(32) * 4;
        let mut dib = Vec::with_capacity(40 + row * n + mask_row * n);
        dib.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER size
        dib.extend_from_slice(&(n as i32).to_le_bytes()); // width
        dib.extend_from_slice(&((n * 2) as i32).to_le_bytes()); // height (XOR + AND)
        dib.extend_from_slice(&1u16.to_le_bytes()); // planes
        dib.extend_from_slice(&32u16.to_le_bytes()); // bit count
        dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        dib.extend_from_slice(&((row * n) as u32).to_le_bytes()); // image size
        dib.extend_from_slice(&[0u8; 16]); // ppm + palette counts
        for y in (0..n).rev() {
            for x in 0..n {
                let i = (y * n + x) * 4;
                dib.extend_from_slice(&[
                    data.rgba[i + 2],
                    data.rgba[i + 1],
                    data.rgba[i],
                    data.rgba[i + 3],
                ]);
            }
        }
        dib.extend(std::iter::repeat_n(0u8, mask_row * n));
        images.push((s, dib));
    }
    let count = images.len() as u16;
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&count.to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (s, dib) in &images {
        let dim = if *s >= 256 { 0u8 } else { *s as u8 };
        out.push(dim);
        out.push(dim);
        out.push(0); // palette colours
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += dib.len() as u32;
    }
    for (_, dib) in &images {
        out.extend_from_slice(dib);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sizes `ketab --icon` writes into `distro/ketab.ico`.
    const ICO_SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

    fn le16(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([bytes[at], bytes[at + 1]])
    }

    fn le32(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    #[test]
    fn icon_64_is_valid_rgba_with_expected_mark() {
        let data = icon(64);
        assert_eq!(data.width, 64);
        assert_eq!(data.height, 64);
        assert_eq!(data.rgba.len(), 64 * 64 * 4);

        let px = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * 64 + x) * 4;
            [
                data.rgba[i],
                data.rgba[i + 1],
                data.rgba[i + 2],
                data.rgba[i + 3],
            ]
        };
        // Rounded corners and the outside of the tile are fully transparent.
        for (x, y) in [(0, 0), (63, 0), (0, 63), (63, 63)] {
            assert_eq!(
                px(x, y),
                [0, 0, 0, 0],
                "corner ({x}, {y}) must be transparent"
            );
        }
        // The centre is deep inside the solid tile.
        assert_eq!(px(32, 32)[3], 255);
        // The three palette colours survive rasterization untouched at 64 px.
        assert_eq!(px(6, 32), [INK[0], INK[1], INK[2], 255], "ink tile");
        assert_eq!(
            px(20, 32),
            [PAPER[0], PAPER[1], PAPER[2], 255],
            "paper page"
        );
        assert_eq!(
            px(33, 20),
            [RIBBON[0], RIBBON[1], RIBBON[2], 255],
            "amber ribbon"
        );
    }

    #[test]
    fn icon_sizes_have_valid_rgba_and_clean_edges() {
        for &size in &ICO_SIZES {
            let data = icon(size);
            let n = size as usize;
            assert_eq!((data.width, data.height), (size, size));
            assert_eq!(data.rgba.len(), n * n * 4, "RGBA length for {size}px");

            let px = |x: usize, y: usize| -> [u8; 4] {
                let i = (y * n + x) * 4;
                [
                    data.rgba[i],
                    data.rgba[i + 1],
                    data.rgba[i + 2],
                    data.rgba[i + 3],
                ]
            };
            for (x, y) in [(0, 0), (n - 1, 0), (0, n - 1), (n - 1, n - 1)] {
                assert_eq!(px(x, y), [0, 0, 0, 0], "{size}px corner ({x}, {y})");
            }
            // The middle of the tile is the opaque page/ribbon area.
            assert_eq!(px(n / 2, n / 2)[3], 255, "{size}px centre must be opaque");

            let (mut partial, mut solid) = (0usize, 0usize);
            for (i, p) in data.rgba.chunks_exact(4).enumerate() {
                match p[3] {
                    0 => assert_eq!(p, [0, 0, 0, 0], "{size}px transparent pixel {i}"),
                    255 => solid += 1,
                    alpha => {
                        partial += 1;
                        // Only the outer rounded tile produces partial coverage,
                        // and every covered sample there is INK. Straight alpha
                        // therefore keeps the RGB exactly INK; premultiplied RGB
                        // would be darker in proportion to `alpha`.
                        assert_eq!(
                            &p[..3],
                            &INK,
                            "{size}px edge pixel {i} (alpha {alpha}) has darkened RGB (premultiplied?)"
                        );
                    }
                }
            }
            assert!(
                partial > 0,
                "{size}px icon should have antialiased edge pixels"
            );
            assert!(solid > 0, "{size}px icon should have opaque pixels");
        }
    }

    #[test]
    fn semi_transparent_pixels_are_not_premultiplied() {
        let data = icon(64);
        // The old bug divided the colour by all 9 samples while alpha was
        // covered/9, so every partially covered pixel came out darker than INK.
        let darkened = data
            .rgba
            .chunks_exact(4)
            .filter(|p| p[3] > 0 && p[3] < 255)
            .filter(|p| p[0] < INK[0] || p[1] < INK[1] || p[2] < INK[2])
            .count();
        assert_eq!(
            darkened, 0,
            "straight-alpha edge pixels must not be darkened by coverage"
        );
    }

    #[test]
    fn ico_bytes_has_sane_directory_and_dib_layout() {
        let bytes = ico_bytes(&ICO_SIZES);
        assert_eq!(le16(&bytes, 0), 0, "reserved");
        assert_eq!(le16(&bytes, 2), 1, "type: icon");
        let count = le16(&bytes, 4) as usize;
        assert_eq!(count, ICO_SIZES.len());
        assert_eq!(count, 7);

        let dir_end = 6 + 16 * count;
        let mut expected_len = dir_end; // = 6 + 16 * n
        for (i, &size) in ICO_SIZES.iter().enumerate() {
            let entry = &bytes[6 + 16 * i..6 + 16 * (i + 1)];
            let dim = if size >= 256 { 0 } else { size as u8 };
            assert_eq!(entry[0], dim, "entry {i} width byte");
            assert_eq!(entry[1], dim, "entry {i} height byte");
            assert_eq!(entry[2], 0, "entry {i} palette count");
            assert_eq!(entry[3], 0, "entry {i} reserved");
            assert_eq!(le16(entry, 4), 1, "entry {i} planes");
            assert_eq!(le16(entry, 6), 32, "entry {i} bits per pixel");

            let len = le32(entry, 8) as usize;
            let offset = le32(entry, 12) as usize;
            let n = size as usize;
            let mask_row = n.div_ceil(32) * 4;
            let expected_dib = 40 + n * n * 4 + mask_row * n;
            assert_eq!(len, expected_dib, "entry {i} DIB length");
            assert_eq!(
                offset, expected_len,
                "entry {i} must start where the previous image ended"
            );
            assert!(offset + len <= bytes.len());

            let dib = &bytes[offset..offset + len];
            assert_eq!(le32(dib, 0), 40, "BITMAPINFOHEADER size");
            assert_eq!(le32(dib, 4) as i32, n as i32, "DIB width");
            assert_eq!(
                le32(dib, 8) as i32,
                (n * 2) as i32,
                "DIB height (XOR + AND)"
            );
            assert_eq!(le16(dib, 12), 1, "DIB planes");
            assert_eq!(le16(dib, 14), 32, "DIB bit count");
            assert_eq!(le32(dib, 16), 0, "BI_RGB");
            assert_eq!(le32(dib, 20) as usize, n * n * 4, "XOR bitmap size");

            // Bottom-up BGRA pixels are the inverse of `icon`'s RGBA rows,
            // with straight alpha preserved.
            let rgba = icon(size).rgba;
            for y in 0..n {
                for x in 0..n {
                    let src = (y * n + x) * 4;
                    let dst = 40 + ((n - 1 - y) * n + x) * 4;
                    assert_eq!(
                        &dib[dst..dst + 4],
                        &[rgba[src + 2], rgba[src + 1], rgba[src], rgba[src + 3]],
                        "{size}px BGRA pixel ({x}, {y})"
                    );
                }
            }
            // The AND mask is all zero: transparency comes from the alpha channel.
            assert!(
                dib[40 + n * n * 4..].iter().all(|&b| b == 0),
                "AND mask for {size}px"
            );
            expected_len += len;
        }
        assert_eq!(bytes.len(), expected_len, "6 + 16*n + sum(DIB sizes)");
        assert_eq!(
            bytes.len(),
            6 + 16 * count
                + ICO_SIZES
                    .iter()
                    .map(|&s| {
                        let n = s as usize;
                        40 + n * n * 4 + n.div_ceil(32) * 4 * n
                    })
                    .sum::<usize>()
        );
    }
}
