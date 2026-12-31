//! Software rasterizer.
//!
//! Everything the viewer shows (PDF text, PDF/EPUB vector art, photos) is
//! flattened into premultiplied RGBA tiles here, so the GPU only ever blits
//! finished tiles. That keeps the program small, works on old GPUs, and keeps
//! text crisp at any zoom because tiles are rasterized at the requested scale.

/// Straight colour, unmultiplied.
pub type Rgba = [u8; 4];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}

impl Pt {
    pub const ZERO: Pt = Pt { x: 0.0, y: 0.0 };

    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    pub const EMPTY: Rect = Rect {
        x0: f32::INFINITY,
        y0: f32::INFINITY,
        x1: f32::NEG_INFINITY,
        y1: f32::NEG_INFINITY,
    };

    #[inline]
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    #[inline]
    pub fn from_xywh(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            x0: x,
            y0: y,
            x1: x + w,
            y1: y + h,
        }
    }

    #[inline]
    pub fn width(&self) -> f32 {
        (self.x1 - self.x0).max(0.0)
    }

    #[inline]
    pub fn height(&self) -> f32 {
        (self.y1 - self.y0).max(0.0)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        !(self.x1 > self.x0 && self.y1 > self.y0)
    }

    #[inline]
    pub fn intersect(&self, o: &Rect) -> Rect {
        Rect {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }

    #[inline]
    pub fn union_pt(&mut self, x: f32, y: f32) {
        self.x0 = self.x0.min(x);
        self.y0 = self.y0.min(y);
        self.x1 = self.x1.max(x);
        self.y1 = self.y1.max(y);
    }

    #[inline]
    pub fn expand(&self, d: f32) -> Rect {
        Rect {
            x0: self.x0 - d,
            y0: self.y0 - d,
            x1: self.x1 + d,
            y1: self.y1 + d,
        }
    }
}

/// Affine matrix: `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Default for Affine {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine {
    pub const IDENTITY: Affine = Affine {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    #[inline]
    pub const fn new(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> Self {
        Self { a, b, c, d, e, f }
    }

    #[inline]
    pub fn translate(tx: f32, ty: f32) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, tx, ty)
    }

    #[inline]
    pub fn scale(sx: f32, sy: f32) -> Self {
        Self::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }

    /// Apply `rhs` first, then `self`.
    #[inline]
    pub fn mul(self, rhs: Affine) -> Affine {
        Affine {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    #[inline]
    pub fn apply(&self, p: Pt) -> Pt {
        Pt::new(
            self.a * p.x + self.c * p.y + self.e,
            self.b * p.x + self.d * p.y + self.f,
        )
    }

    pub fn det(&self) -> f32 {
        self.a * self.d - self.b * self.c
    }

    pub fn invert(&self) -> Option<Affine> {
        let det = self.det();
        if det.abs() < 1e-12 || !det.is_finite() {
            return None;
        }
        let id = 1.0 / det;
        Some(Affine {
            a: self.d * id,
            b: -self.b * id,
            c: -self.c * id,
            d: self.a * id,
            e: (self.c * self.f - self.d * self.e) * id,
            f: (self.b * self.e - self.a * self.f) * id,
        })
    }

    /// True when the matrix maps axis aligned rectangles to axis aligned
    /// rectangles (no rotation or skew), which allows fast paths.
    pub fn is_axis_aligned(&self) -> bool {
        self.b.abs() < 1e-6 && self.c.abs() < 1e-6
    }
}

// -- Paths ------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub enum Cmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

#[derive(Clone, Debug)]
pub struct Path {
    pub cmds: Vec<Cmd>,
    pub rule: FillRule,
    /// End point of the last segment, in the same space as the commands.
    cur: Pt,
    /// Start point of the current subpath (`Close` returns here).
    start: Pt,
}

impl Default for Path {
    fn default() -> Self {
        Self::new(FillRule::NonZero)
    }
}

impl Path {
    pub fn new(rule: FillRule) -> Self {
        Self {
            cmds: Vec::new(),
            rule,
            cur: Pt::ZERO,
            start: Pt::ZERO,
        }
    }

    #[inline]
    pub fn move_to(&mut self, x: f32, y: f32) {
        self.cmds.push(Cmd::MoveTo(x, y));
        self.cur = Pt::new(x, y);
        self.start = self.cur;
    }

    #[inline]
    pub fn line_to(&mut self, x: f32, y: f32) {
        self.cmds.push(Cmd::LineTo(x, y));
        self.cur = Pt::new(x, y);
    }

    #[inline]
    pub fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.cmds.push(Cmd::QuadTo(cx, cy, x, y));
        self.cur = Pt::new(x, y);
    }

    #[inline]
    pub fn cubic_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        self.cmds.push(Cmd::CubicTo(c1x, c1y, c2x, c2y, x, y));
        self.cur = Pt::new(x, y);
    }

    #[inline]
    pub fn close(&mut self) {
        self.cmds.push(Cmd::Close);
        self.cur = self.start;
    }

    /// End point of the path, used by the PDF `v` and `y` curve operators.
    #[inline]
    pub fn current_point(&self) -> Pt {
        self.cur
    }

    pub fn is_empty(&self) -> bool {
        self.cmds.is_empty()
    }

    pub fn bounds(&self) -> Rect {
        let mut r = Rect::EMPTY;
        let mut cx = 0.0f32;
        let mut cy = 0.0f32;
        for c in &self.cmds {
            match *c {
                Cmd::MoveTo(x, y) | Cmd::LineTo(x, y) => {
                    cx = x;
                    cy = y;
                    r.union_pt(x, y);
                }
                Cmd::QuadTo(qx, qy, x, y) => {
                    r.union_pt(qx, qy);
                    r.union_pt(x, y);
                    cx = x;
                    cy = y;
                }
                Cmd::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                    r.union_pt(c1x, c1y);
                    r.union_pt(c2x, c2y);
                    r.union_pt(x, y);
                    cx = x;
                    cy = y;
                }
                Cmd::Close => {}
            }
        }
        let _ = (cx, cy);
        if r.is_empty() {
            Rect::EMPTY
        } else {
            r
        }
    }

    /// Flatten into device space line segments (x0, y0, x1, y1).
    pub fn flatten(&self, m: &Affine, tol: f32, out: &mut Vec<(f32, f32, f32, f32)>) {
        let mut cur = Pt::ZERO;
        let mut start = Pt::ZERO;
        let tol = tol.max(0.05);
        for cmd in &self.cmds {
            match *cmd {
                Cmd::MoveTo(x, y) => {
                    cur = Pt::new(x, y);
                    start = cur;
                }
                Cmd::LineTo(x, y) => {
                    let p = Pt::new(x, y);
                    push_seg(m, cur, p, out);
                    cur = p;
                }
                Cmd::QuadTo(qx, qy, x, y) => {
                    let p = Pt::new(x, y);
                    let q = Pt::new(qx, qy);
                    flatten_quad(m, cur, q, p, 0, tol, out);
                    cur = p;
                }
                Cmd::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                    let c1 = Pt::new(c1x, c1y);
                    let c2 = Pt::new(c2x, c2y);
                    let p = Pt::new(x, y);
                    flatten_cubic(m, [cur, c1, c2, p], 0, tol, out);
                    cur = p;
                }
                Cmd::Close => {
                    if cur != start {
                        push_seg(m, cur, start, out);
                        cur = start;
                    }
                }
            }
        }
    }
}

#[inline]
fn push_seg(m: &Affine, a: Pt, b: Pt, out: &mut Vec<(f32, f32, f32, f32)>) {
    let (ax, ay) = (m.a * a.x + m.c * a.y + m.e, m.b * a.x + m.d * a.y + m.f);
    let (bx, by) = (m.a * b.x + m.c * b.y + m.e, m.b * b.x + m.d * b.y + m.f);
    out.push((ax, ay, bx, by));
}

fn flatten_quad(
    m: &Affine,
    p0: Pt,
    p1: Pt,
    p2: Pt,
    depth: u32,
    tol: f32,
    out: &mut Vec<(f32, f32, f32, f32)>,
) {
    // Flatness test in device space.
    let d = dist_dev(m, p1, p0, p2);
    if depth >= 12 || d <= tol {
        push_seg(m, p0, p2, out);
        return;
    }
    let p01 = mid(p0, p1);
    let p12 = mid(p1, p2);
    let p012 = mid(p01, p12);
    flatten_quad(m, p0, p01, p012, depth + 1, tol, out);
    flatten_quad(m, p012, p12, p2, depth + 1, tol, out);
}

fn flatten_cubic(
    m: &Affine,
    pts: [Pt; 4],
    depth: u32,
    tol: f32,
    out: &mut Vec<(f32, f32, f32, f32)>,
) {
    let [p0, p1, p2, p3] = pts;
    let d = dist_dev(m, p1, p0, p3).max(dist_dev(m, p2, p0, p3));
    if depth >= 14 || d <= tol {
        push_seg(m, p0, p3, out);
        return;
    }
    let p01 = mid(p0, p1);
    let p12 = mid(p1, p2);
    let p23 = mid(p2, p3);
    let p012 = mid(p01, p12);
    let p123 = mid(p12, p23);
    let p0123 = mid(p012, p123);
    flatten_cubic(m, [p0, p01, p012, p0123], depth + 1, tol, out);
    flatten_cubic(m, [p0123, p123, p23, p3], depth + 1, tol, out);
}

#[inline]
fn mid(a: Pt, b: Pt) -> Pt {
    Pt::new(0.5 * (a.x + b.x), 0.5 * (a.y + b.y))
}

/// Distance of control point `c` from the line `a`-`b`, in device pixels.
fn dist_dev(m: &Affine, c: Pt, a: Pt, b: Pt) -> f32 {
    let pa = m.apply(a);
    let pb = m.apply(b);
    let pc = m.apply(c);
    let dx = pb.x - pa.x;
    let dy = pb.y - pa.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-6 {
        return ((pc.x - pa.x).powi(2) + (pc.y - pa.y).powi(2)).sqrt();
    }
    ((pc.x - pa.x) * dy - (pc.y - pa.y) * dx).abs() / len
}

// -- Canvas -----------------------------------------------------------------

/// Premultiplied RGBA8 canvas, one pixel per `u32` (`r | g<<8 | b<<16 | a<<24`).
#[derive(Clone)]
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
    /// Scratch row used while scan converting (len = w + 2).
    cov: Vec<f32>,
    edges: Vec<(f32, f32, f32, f32)>,
    order: Vec<u32>,
    active: Vec<u32>,
    crossings: Vec<(f32, i32)>,
}

const SUBSAMPLES: usize = 4;

impl Canvas {
    pub fn new(w: usize, h: usize, bg: Rgba) -> Self {
        let n = w * h;
        // Build the backing store already filled: the old code zeroed the
        // allocation and then wrote the background over it, touching every
        // page of a new tile twice.
        let px = if bg[3] > 0 {
            vec![pack_premul(bg[0], bg[1], bg[2], bg[3]); n]
        } else {
            vec![0u32; n]
        };
        Self {
            w,
            h,
            px,
            cov: vec![0.0; w + 2],
            edges: Vec::new(),
            order: Vec::new(),
            active: Vec::new(),
            crossings: Vec::new(),
        }
    }

    #[inline]
    pub fn as_color32(&self) -> Vec<eframe::egui::Color32> {
        self.px.iter().map(|&p| unpack_to_color32(p)).collect()
    }

    /// Fill a path. `m` maps path space to canvas pixels.
    pub fn fill(&mut self, path: &Path, m: &Affine, color: Rgba, alpha: f32, clip: Rect) {
        if color[3] == 0 || alpha <= 0.0 {
            return;
        }
        let clip = clip.intersect(&Rect::from_xywh(0.0, 0.0, self.w as f32, self.h as f32));
        if clip.is_empty() {
            return;
        }
        self.edges.clear();
        path.flatten(m, 0.22, &mut self.edges);
        if self.edges.is_empty() {
            return;
        }

        let mut ymin = f32::INFINITY;
        let mut ymax = f32::NEG_INFINITY;
        for e in &self.edges {
            ymin = ymin.min(e.1.min(e.3));
            ymax = ymax.max(e.1.max(e.3));
        }
        let row0 = ymin.max(clip.y0).floor().max(0.0) as usize;
        let row1 = (ymax.min(clip.y1).ceil().max(0.0) as usize).min(self.h);
        if row0 >= row1 {
            return;
        }

        // Order edges by their top y so the active list can be maintained.
        self.order.clear();
        self.order.extend(0..self.edges.len() as u32);
        let edges = &self.edges;
        self.order.sort_unstable_by(|&a, &b| {
            edges[a as usize]
                .1
                .min(edges[a as usize].3)
                .partial_cmp(&edges[b as usize].1.min(edges[b as usize].3))
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let n = self.edges.len();
        let mut next = 0usize;
        self.active.clear();
        let color_f = [color[0] as f32, color[1] as f32, color[2] as f32];

        for ry in row0..row1 {
            let ytop = ry as f32;
            let ybot = ytop + 1.0;
            while next < n {
                let i = self.order[next] as usize;
                let e = &self.edges[i];
                let y0 = e.1.min(e.3);
                if y0 < ybot {
                    self.active.push(i as u32);
                    next += 1;
                } else {
                    break;
                }
            }
            let edges = &self.edges;
            self.active.retain(|&i| {
                let e = &edges[i as usize];
                e.1.max(e.3) > ytop && e.1.min(e.3) < ybot
            });
            if self.active.is_empty() {
                continue;
            }

            // Accumulate antialiased coverage for this row.
            let xlo = clip.x0.max(0.0);
            let xhi = clip.x1.min(self.w as f32);
            let cov_len = self.cov.len();
            for s in 0..SUBSAMPLES {
                let y = ytop + (s as f32 + 0.5) / SUBSAMPLES as f32;
                self.crossings.clear();
                for &i in &self.active {
                    let e = &self.edges[i as usize];
                    let (x0, y0, x1, y1) = *e;
                    let (ya, xa, yb, xb) = if y0 <= y1 {
                        (y0, x0, y1, x1)
                    } else {
                        (y1, x1, y0, x0)
                    };
                    if y < ya || y >= yb {
                        continue;
                    }
                    let t = (y - ya) / (yb - ya);
                    let x = xa + (xb - xa) * t;
                    let dir = if y1 > y0 { 1 } else { -1 };
                    self.crossings.push((x, dir));
                }
                if self.crossings.len() < 2 {
                    continue;
                }
                self.crossings.sort_unstable_by(|a, b| {
                    a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal)
                });
                let amount = 1.0 / SUBSAMPLES as f32;
                let even_odd = path.rule == FillRule::EvenOdd;
                let mut wind = 0i32;
                let mut span_start = 0.0f32;
                let mut inside = false;
                for &(x, dir) in &self.crossings {
                    let was = inside;
                    if even_odd {
                        wind ^= 1;
                    } else {
                        wind += dir;
                    }
                    inside = wind != 0;
                    if !was && inside {
                        span_start = x;
                    } else if was && !inside {
                        add_span(&mut self.cov[..cov_len], span_start, x, amount, xlo, xhi);
                    }
                }
            }

            // Composite the row.
            let base = ry * self.w;
            let x_from = xlo.floor().max(0.0) as usize;
            let x_to = (xhi.ceil().max(0.0) as usize).min(self.w);
            for x in x_from..x_to {
                let c = self.cov[x];
                if c <= 0.001 {
                    continue;
                }
                let a = (c * alpha).min(1.0);
                if a <= 0.0 {
                    continue;
                }
                blend_px(&mut self.px[base + x], color_f, a);
            }
            let clear_to = (xhi.ceil() as usize + 1).min(cov_len);
            if x_from < clear_to {
                self.cov[x_from..clear_to].fill(0.0);
            }
        }
        // Keep scratch buffers from growing without bound on huge pages.
        if self.edges.capacity() > 1 << 20 {
            self.edges.clear();
            self.edges.shrink_to_fit();
            self.order.clear();
            self.order.shrink_to_fit();
        }
    }

    /// Draw an image: `unit` maps the image's unit square to canvas pixels.
    pub fn draw_image(
        &mut self,
        img: &Pixmap,
        unit: &Affine,
        alpha: f32,
        mask: Option<&Pixmap>,
        clip: Rect,
    ) {
        let inv = match unit.invert() {
            Some(i) => i,
            None => return,
        };
        let clip = clip.intersect(&Rect::from_xywh(0.0, 0.0, self.w as f32, self.h as f32));
        if clip.is_empty() || img.w == 0 || img.h == 0 {
            return;
        }
        // Bounding box of the mapped unit square.
        let corners = [
            unit.apply(Pt::new(0.0, 0.0)),
            unit.apply(Pt::new(1.0, 0.0)),
            unit.apply(Pt::new(0.0, 1.0)),
            unit.apply(Pt::new(1.0, 1.0)),
        ];
        let mut bb = Rect::EMPTY;
        for c in corners {
            bb.union_pt(c.x, c.y);
        }
        let bb = bb.intersect(&clip);
        if bb.is_empty() {
            return;
        }
        let x0 = bb.x0.floor().max(0.0) as usize;
        let x1 = (bb.x1.ceil() as usize).min(self.w);
        let y0 = bb.y0.floor().max(0.0) as usize;
        let y1 = (bb.y1.ceil() as usize).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // A mask with an empty bitmap is ignored, like an absent one.
        let mask = mask.and_then(|m| if m.w > 0 && m.h > 0 { Some(m) } else { None });
        let (dst_w, dst_h) = (self.w, self.h);
        if mask.is_some() {
            draw_image_pixels::<true>(
                &mut self.px[..dst_w * dst_h],
                dst_w,
                img,
                &inv,
                alpha,
                mask,
                x0,
                x1,
                y0,
                y1,
            );
        } else {
            draw_image_pixels::<false>(
                &mut self.px[..dst_w * dst_h],
                dst_w,
                img,
                &inv,
                alpha,
                None,
                x0,
                x1,
                y0,
                y1,
            );
        }
    }
}

/// Inner loop of `Canvas::draw_image`, split out so the masked and unmasked
/// cases compile to separate straight-line code (no `Option` test per pixel).
///
/// The row-dependent products `inv.c * py` and `inv.d * py` are hoisted out of
/// the x loop. The remaining arithmetic keeps the original operation order
/// (`(inv.a * px + inv.c * py) + inv.e`), so the mapped coordinates - and with
/// them the `0 <= u,v < 1` coverage test on the image boundary - are bit-for-bit
/// what they were before. That matters for rotated images, where a pixel centre
/// can land exactly on the border of the unit square.
#[allow(clippy::too_many_arguments)]
fn draw_image_pixels<const WITH_MASK: bool>(
    dst: &mut [u32],
    dst_w: usize,
    img: &Pixmap,
    inv: &Affine,
    alpha: f32,
    mask: Option<&Pixmap>,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
) {
    // Sampling offsets: centre of the source texel grid.
    let iw = img.w as f32;
    let ih = img.h as f32;
    // `WITH_MASK` is a compile-time constant, so this unwrap only exists in
    // the masked instantiation; draw_image passes `Some` there.
    let m = if WITH_MASK { mask } else { None };
    for y in y0..y1 {
        let row = y * dst_w;
        let py = y as f32 + 0.5;
        let cpy = inv.c * py;
        let dpy = inv.d * py;
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let u = (inv.a * px + cpy) + inv.e;
            let v = (inv.b * px + dpy) + inv.f;
            if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                continue;
            }
            let (r, g, b, a) = sample_bilinear(&img.px, img.w, img.h, u * iw - 0.5, v * ih - 0.5);
            // `r..a` are premultiplied; scale by global alpha and mask coverage.
            let mut k = alpha;
            if WITH_MASK {
                if let Some(m) = m {
                    let (_, _, _, ma) = sample_bilinear(
                        &m.px,
                        m.w,
                        m.h,
                        u * m.w as f32 - 0.5,
                        v * m.h as f32 - 0.5,
                    );
                    k *= ma / 255.0;
                }
            }
            let an = a * k;
            if an <= 0.5 {
                continue;
            }
            blend_premult(&mut dst[row + x], [r * k, g * k, b * k, an]);
        }
    }
}

#[inline]
fn add_span(cov: &mut [f32], x0: f32, x1: f32, amount: f32, xlo: f32, xhi: f32) {
    let x0 = x0.max(xlo);
    let x1 = x1.min(xhi);
    if !matches!(x1.partial_cmp(&x0), Some(std::cmp::Ordering::Greater)) || !x0.is_finite() {
        return;
    }
    let len = cov.len();
    let a = x0.max(0.0);
    let b = x1.min(len as f32);
    if b <= a {
        return;
    }
    let i0 = a as usize;
    let i1 = b as usize;
    if i0 == i1 {
        cov[i0] += (b - a) * amount;
        return;
    }
    cov[i0] += (i0 as f32 + 1.0 - a) * amount;
    for c in cov.iter_mut().take(i1).skip(i0 + 1) {
        *c += amount;
    }
    if i1 < len {
        cov[i1] += (b - i1 as f32) * amount;
    }
}

#[inline]
pub fn pack_premul(r: u8, g: u8, b: u8, a: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16) | ((a as u32) << 24)
}

#[inline]
fn unpack_to_color32(p: u32) -> eframe::egui::Color32 {
    eframe::egui::Color32::from_rgba_premultiplied(
        (p & 0xFF) as u8,
        ((p >> 8) & 0xFF) as u8,
        ((p >> 16) & 0xFF) as u8,
        ((p >> 24) & 0xFF) as u8,
    )
}

#[inline]
fn blend_px(dst: &mut u32, color: [f32; 3], a: f32) {
    let d = *dst;
    let dr = (d & 0xFF) as f32;
    let dg = ((d >> 8) & 0xFF) as f32;
    let db = ((d >> 16) & 0xFF) as f32;
    let da = ((d >> 24) & 0xFF) as f32;
    let ia = 1.0 - a;
    let r = (color[0] * a + dr * ia).clamp(0.0, 255.0) as u32;
    let g = (color[1] * a + dg * ia).clamp(0.0, 255.0) as u32;
    let b = (color[2] * a + db * ia).clamp(0.0, 255.0) as u32;
    let al = (255.0 * a + da * ia).clamp(0.0, 255.0) as u32;
    *dst = r | (g << 8) | (b << 16) | (al << 24);
}

#[inline]
fn blend_premult(dst: &mut u32, src: [f32; 4]) {
    let ia = 1.0 - (src[3] / 255.0).min(1.0);
    let d = *dst;
    let dr = (d & 0xFF) as f32;
    let dg = ((d >> 8) & 0xFF) as f32;
    let db = ((d >> 16) & 0xFF) as f32;
    let da = ((d >> 24) & 0xFF) as f32;
    let r = (src[0] + dr * ia).clamp(0.0, 255.0) as u32;
    let g = (src[1] + dg * ia).clamp(0.0, 255.0) as u32;
    let b = (src[2] + db * ia).clamp(0.0, 255.0) as u32;
    let a = (src[3] + da * ia).clamp(0.0, 255.0) as u32;
    *dst = r | (g << 8) | (b << 16) | (a << 24);
}

/// Bilinear sample of a premultiplied RGBA image at (fx, fy) in texel space.
pub fn sample_bilinear(px: &[u32], w: usize, h: usize, fx: f32, fy: f32) -> (f32, f32, f32, f32) {
    if w == 0 || h == 0 || px.len() < w * h {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let fx = fx.clamp(0.0, (w - 1) as f32);
    let fy = fy.clamp(0.0, (h - 1) as f32);
    // Branchless clamps: non-negative finite coordinates are the norm here.
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let row0 = &px[y0 * w..y0 * w + w];
    let row1 = &px[y1 * w..y1 * w + w];
    let (p00, p10, p01, p11) = (row0[x0], row0[x1], row1[x0], row1[x1]);
    // Explicit channels instead of a loop with runtime shifts: the order of
    // the floating-point operations is identical to the original, so results
    // are bit-for-bit the same.
    (
        bilinear_channel(p00 & 0xFF, p10 & 0xFF, p01 & 0xFF, p11 & 0xFF, tx, ty),
        bilinear_channel(
            (p00 >> 8) & 0xFF,
            (p10 >> 8) & 0xFF,
            (p01 >> 8) & 0xFF,
            (p11 >> 8) & 0xFF,
            tx,
            ty,
        ),
        bilinear_channel(
            (p00 >> 16) & 0xFF,
            (p10 >> 16) & 0xFF,
            (p01 >> 16) & 0xFF,
            (p11 >> 16) & 0xFF,
            tx,
            ty,
        ),
        bilinear_channel(p00 >> 24, p10 >> 24, p01 >> 24, p11 >> 24, tx, ty),
    )
}

/// Interpolate one 8-bit channel: bilinear with weights `tx`/`ty` (0..1).
#[inline(always)]
fn bilinear_channel(c00: u32, c10: u32, c01: u32, c11: u32, tx: f32, ty: f32) -> f32 {
    let top = c00 as f32 + (c10 as f32 - c00 as f32) * tx;
    let bot = c01 as f32 + (c11 as f32 - c01 as f32) * tx;
    top + (bot - top) * ty
}

/// A decoded image, premultiplied RGBA8.
#[derive(Clone)]
pub struct Pixmap {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

impl Pixmap {
    /// Premultiply straight RGBA8 into our internal format.
    pub fn from_rgba_straight(w: usize, h: usize, rgba: &[u8]) -> Self {
        let chunks = rgba.as_chunks::<4>().0;
        let mut px = Vec::with_capacity(chunks.len());
        for c in chunks {
            let a = c[3] as u32;
            if a == 255 {
                // Opaque pixels are the norm for scans and photos: no
                // multiplication or division needed.
                px.push(c[0] as u32 | (c[1] as u32) << 8 | (c[2] as u32) << 16 | 0xFF00_0000);
            } else if a == 0 {
                // Fully transparent premultiplies to exactly zero.
                px.push(0);
            } else {
                let r = (c[0] as u32 * a + 127) / 255;
                let g = (c[1] as u32 * a + 127) / 255;
                let b = (c[2] as u32 * a + 127) / 255;
                px.push(r | (g << 8) | (b << 16) | (a << 24));
            }
        }
        Self { w, h, px }
    }

    /// Premultiplied BGRA (as produced by WIC) into our internal format.
    pub fn from_bgra_premul(w: usize, h: usize, bgra: &[u8]) -> Self {
        // A pure byte shuffle; collected directly so the length is exact and
        // LLVM can unroll/vectorise the loop without capacity growth checks.
        let px: Vec<u32> = bgra
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                c[2] as u32 | ((c[1] as u32) << 8) | ((c[0] as u32) << 16) | ((c[3] as u32) << 24)
            })
            .collect();
        Self { w, h, px }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_tracks_current_point() {
        let mut p = Path::new(FillRule::NonZero);
        p.move_to(1.0, 2.0);
        p.line_to(3.0, 4.0);
        assert_eq!(p.current_point(), Pt::new(3.0, 4.0));
        p.close();
        assert_eq!(p.current_point(), Pt::new(1.0, 2.0));
        p.move_to(5.0, 6.0);
        p.cubic_to(6.0, 6.0, 7.0, 7.0, 8.0, 9.0);
        assert_eq!(p.current_point(), Pt::new(8.0, 9.0));
    }

    fn lcg(state: &mut u64) -> u32 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (*state >> 32) as u32
    }

    fn noise_pixmap(w: usize, h: usize, seed: u64) -> Pixmap {
        let mut s = seed;
        Pixmap {
            w,
            h,
            px: (0..w * h).map(|_| lcg(&mut s)).collect(),
        }
    }

    #[test]
    fn canvas_new_starts_filled_with_the_background() {
        for bg in [
            [255u8, 255, 255, 255],
            [248, 246, 242, 255],
            [10, 20, 30, 255],
            [0, 0, 0, 0],
            [7, 8, 9, 0],
        ] {
            let c = Canvas::new(5, 3, bg);
            assert_eq!((c.w, c.h, c.px.len()), (5, 3, 15));
            // A fully transparent background leaves the zeroed (empty) pixels.
            let want = if bg[3] > 0 {
                pack_premul(bg[0], bg[1], bg[2], bg[3])
            } else {
                0
            };
            assert!(c.px.iter().all(|&p| p == want), "bg {bg:?}");
        }
        let empty = Canvas::new(0, 0, [1, 2, 3, 255]);
        assert!(empty.px.is_empty());
    }

    #[test]
    fn as_color32_preserves_premultiplied_channels() {
        let pm = noise_pixmap(17, 9, 7);
        let c = Canvas {
            w: 17,
            h: 9,
            px: pm.px.clone(),
            cov: vec![0.0; 19],
            edges: Vec::new(),
            order: Vec::new(),
            active: Vec::new(),
            crossings: Vec::new(),
        };
        let colors = c.as_color32();
        assert_eq!(colors.len(), pm.px.len());
        for (i, &p) in pm.px.iter().enumerate() {
            let want = eframe::egui::Color32::from_rgba_premultiplied(
                (p & 0xFF) as u8,
                ((p >> 8) & 0xFF) as u8,
                ((p >> 16) & 0xFF) as u8,
                ((p >> 24) & 0xFF) as u8,
            );
            assert_eq!(colors[i], want, "pixel {i}");
        }
    }

    /// Baseline per-pixel float bilinear sampler, for bit-exact comparison.
    fn baseline_sample_bilinear(
        px: &[u32],
        w: usize,
        h: usize,
        fx: f32,
        fy: f32,
    ) -> (f32, f32, f32, f32) {
        if w == 0 || h == 0 {
            return (0.0, 0.0, 0.0, 0.0);
        }
        let fx = fx.clamp(0.0, (w - 1) as f32);
        let fy = fy.clamp(0.0, (h - 1) as f32);
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(w - 1);
        let y1 = (y0 + 1).min(h - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let p00 = px[y0 * w + x0];
        let p10 = px[y0 * w + x1];
        let p01 = px[y1 * w + x0];
        let p11 = px[y1 * w + x1];
        let mut out = [0.0f32; 4];
        for (ch, slot) in out.iter_mut().enumerate() {
            let sh = ch * 8;
            let c00 = ((p00 >> sh) & 0xFF) as f32;
            let c10 = ((p10 >> sh) & 0xFF) as f32;
            let c01 = ((p01 >> sh) & 0xFF) as f32;
            let c11 = ((p11 >> sh) & 0xFF) as f32;
            let top = c00 + (c10 - c00) * tx;
            let bot = c01 + (c11 - c01) * tx;
            *slot = top + (bot - top) * ty;
        }
        (out[0], out[1], out[2], out[3])
    }

    #[test]
    fn sample_bilinear_is_bit_identical_to_the_original() {
        assert_eq!(sample_bilinear(&[], 0, 0, 0.0, 0.0), (0.0, 0.0, 0.0, 0.0));
        assert_eq!(
            sample_bilinear(&[], 4, 4, 1.0, 1.0),
            (0.0, 0.0, 0.0, 0.0),
            "short buffer is rejected"
        );
        for &(w, h) in &[(1usize, 1usize), (2, 2), (7, 5), (64, 33)] {
            let pm = noise_pixmap(w, h, 0xBEEF + w as u64);
            let mut coords: Vec<f32> = vec![
                -10.0,
                -0.25,
                0.0,
                0.5,
                1.0,
                (w - 1) as f32 * 0.5,
                (w - 1) as f32,
                (w - 1) as f32 + 0.25,
                w as f32 + 9.0,
                0.0001,
                0.9999,
            ];
            let mut s = 99u64;
            for _ in 0..50 {
                coords.push((lcg(&mut s) as f32 / u32::MAX as f32) * (w as f32 + 2.0) - 1.0);
            }
            for (i, &fx) in coords.iter().enumerate() {
                let fy = coords[(i * 7 + 3) % coords.len()];
                let got = sample_bilinear(&pm.px, w, h, fx, fy);
                let want = baseline_sample_bilinear(&pm.px, w, h, fx, fy);
                // Compare bit patterns: the arithmetic order is unchanged.
                assert_eq!(
                    [
                        got.0.to_bits(),
                        got.1.to_bits(),
                        got.2.to_bits(),
                        got.3.to_bits()
                    ],
                    [
                        want.0.to_bits(),
                        want.1.to_bits(),
                        want.2.to_bits(),
                        want.3.to_bits()
                    ],
                    "{w}x{h} at ({fx}, {fy})"
                );
            }
        }
    }

    #[test]
    fn premultiplied_conversions_are_exact() {
        let mut s = 1234u64;
        let n = 257usize;
        let rgba: Vec<u8> = (0..n * 4)
            .map(|i| {
                if i % 4 == 3 {
                    [0u8, 255, 1, 127, 254, 128][(i / 4) % 6]
                } else {
                    lcg(&mut s) as u8
                }
            })
            .collect();
        let pm = Pixmap::from_rgba_straight(257, 1, &rgba);
        assert_eq!((pm.w, pm.h, pm.px.len()), (257, 1, 257));
        for i in 0..n {
            let (r, g, b, a) = (
                rgba[i * 4] as u32,
                rgba[i * 4 + 1] as u32,
                rgba[i * 4 + 2] as u32,
                rgba[i * 4 + 3] as u32,
            );
            let want = (r * a + 127) / 255
                | (((g * a + 127) / 255) << 8)
                | (((b * a + 127) / 255) << 16)
                | (a << 24);
            assert_eq!(pm.px[i], want, "straight pixel {i}");
            if a == 0 {
                assert_eq!(pm.px[i], 0);
            }
            if a == 255 {
                assert_eq!(pm.px[i], r | (g << 8) | (b << 16) | 0xFF00_0000);
            }
            // Premultiplied colour never exceeds alpha for valid premultiplied data.
            assert!(
                pm.px[i] & 0xFF <= a && (pm.px[i] >> 8) & 0xFF <= a && (pm.px[i] >> 16) & 0xFF <= a
            );
        }
        // from_bgra_premul is a pure channel swizzle.
        let bgra: Vec<u8> = (0..n * 4).map(|_| lcg(&mut s) as u8).collect();
        let pm = Pixmap::from_bgra_premul(1, 257, &bgra);
        assert_eq!((pm.w, pm.h, pm.px.len()), (1, 257, 257));
        for i in 0..n {
            let want = bgra[i * 4 + 2] as u32
                | ((bgra[i * 4 + 1] as u32) << 8)
                | ((bgra[i * 4] as u32) << 16)
                | ((bgra[i * 4 + 3] as u32) << 24);
            assert_eq!(pm.px[i], want, "bgra pixel {i}");
        }
    }

    /// Baseline `Canvas::draw_image` inner loop (copied verbatim from the
    /// backup) for differential testing of the hoisted version.
    fn baseline_draw_image(
        dst: &mut Canvas,
        img: &Pixmap,
        unit: &Affine,
        alpha: f32,
        mask: Option<&Pixmap>,
        clip: Rect,
    ) {
        let inv = match unit.invert() {
            Some(i) => i,
            None => return,
        };
        let clip = clip.intersect(&Rect::from_xywh(0.0, 0.0, dst.w as f32, dst.h as f32));
        if clip.is_empty() || img.w == 0 || img.h == 0 {
            return;
        }
        let corners = [
            unit.apply(Pt::new(0.0, 0.0)),
            unit.apply(Pt::new(1.0, 0.0)),
            unit.apply(Pt::new(0.0, 1.0)),
            unit.apply(Pt::new(1.0, 1.0)),
        ];
        let mut bb = Rect::EMPTY;
        for c in corners {
            bb.union_pt(c.x, c.y);
        }
        let bb = bb.intersect(&clip);
        if bb.is_empty() {
            return;
        }
        let x0 = bb.x0.floor().max(0.0) as usize;
        let x1 = (bb.x1.ceil() as usize).min(dst.w);
        let y0 = bb.y0.floor().max(0.0) as usize;
        let y1 = (bb.y1.ceil() as usize).min(dst.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for y in y0..y1 {
            let row = y * dst.w;
            for x in x0..x1 {
                let p = Pt::new(x as f32 + 0.5, y as f32 + 0.5);
                let u = inv.a * p.x + inv.c * p.y + inv.e;
                let v = inv.b * p.x + inv.d * p.y + inv.f;
                if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                    continue;
                }
                let (r, g, b, a) = sample_bilinear(
                    &img.px,
                    img.w,
                    img.h,
                    u * img.w as f32 - 0.5,
                    v * img.h as f32 - 0.5,
                );
                let mut cov = 1.0;
                if let Some(m) = mask {
                    if m.w > 0 && m.h > 0 {
                        let (_, _, _, ma) = sample_bilinear(
                            &m.px,
                            m.w,
                            m.h,
                            u * m.w as f32 - 0.5,
                            v * m.h as f32 - 0.5,
                        );
                        cov = ma / 255.0;
                    }
                }
                let k = alpha * cov;
                let an = a * k;
                if an <= 0.5 {
                    continue;
                }
                blend_premult(&mut dst.px[row + x], [r * k, g * k, b * k, an]);
            }
        }
    }

    #[test]
    fn draw_image_matches_the_baseline_for_affine_maps_masks_and_alpha() {
        let img = noise_pixmap(37, 23, 0xABCD);
        let mask = noise_pixmap(19, 13, 0x1234);
        let transforms = [
            Affine::new(120.0, 0.0, 0.0, 80.0, 20.0, 15.0), // axis-aligned scale
            Affine::new(160.0, 0.0, 0.0, 100.0, -12.0, -8.0), // partly outside the canvas
            Affine::new(70.0, 40.0, -35.0, 65.0, 90.0, 30.0), // rotated + skewed
            Affine::new(-90.0, 10.0, 15.0, 70.0, 230.0, 20.0), // mirrored horizontally
            Affine::new(0.3, 0.0, 0.0, 0.3, 5.0, 5.0),      // tiny
            Affine::new(500.0, 0.0, 0.0, 500.0, 10.0, 10.0), // larger than the canvas
        ];
        let clips = [
            Rect::from_xywh(0.0, 0.0, 256.0, 200.0),
            Rect::new(30.0, 25.0, 140.0, 120.0),
            Rect::new(200.0, 150.0, 210.0, 160.0),
        ];
        let alphas = [1.0f32, 0.5, 0.0, 1.5];
        let mut worst = 0i32;
        let mut compared = 0usize;
        for (ti, unit) in transforms.iter().enumerate() {
            for &alpha in &alphas {
                for &clip in &clips {
                    for (mi, m) in [
                        None,
                        Some(&mask),
                        Some(&Pixmap {
                            w: 0,
                            h: 0,
                            px: Vec::new(),
                        }),
                    ]
                    .iter()
                    .enumerate()
                    {
                        let mut got = Canvas::new(180, 140, [250, 248, 240, 255]);
                        let mut want = Canvas::new(180, 140, [250, 248, 240, 255]);
                        got.draw_image(&img, unit, alpha, *m, clip);
                        baseline_draw_image(&mut want, &img, unit, alpha, *m, clip);
                        assert_eq!(got.px.len(), want.px.len());
                        for (i, (&a, &b)) in got.px.iter().zip(want.px.iter()).enumerate() {
                            let d = (0..4)
                                .map(|ch| {
                                    (((a >> (ch * 8)) & 0xFF) as i32
                                        - ((b >> (ch * 8)) & 0xFF) as i32)
                                        .abs()
                                })
                                .max()
                                .unwrap();
                            worst = worst.max(d);
                            compared += 1;
                            assert_eq!(d, 0, "transform {ti} alpha {alpha} mask {mi} pixel {i}: new {a:#010x} vs baseline {b:#010x}");
                        }
                    }
                }
            }
        }
        assert!(compared > 100_000);
        assert_eq!(worst, 0, "draw_image must match the baseline bit-for-bit");

        // A non-invertible transform must leave the canvas untouched.
        let mut c = Canvas::new(8, 8, [1, 2, 3, 255]);
        let before = c.px.clone();
        c.draw_image(
            &img,
            &Affine::new(0.0, 0.0, 0.0, 0.0, 1.0, 1.0),
            1.0,
            None,
            Rect::from_xywh(0.0, 0.0, 8.0, 8.0),
        );
        assert_eq!(c.px, before);
    }

    #[test]
    fn fill_keeps_antialiased_coverage_and_fill_rules() {
        let full = Rect::from_xywh(0.0, 0.0, 32.0, 32.0);
        let rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
            let mut p = Path::new(FillRule::NonZero);
            p.move_to(x0, y0);
            p.line_to(x1, y0);
            p.line_to(x1, y1);
            p.line_to(x0, y1);
            p.close();
            p
        };
        // Pixel-aligned rectangle: every interior pixel fully covered, outside untouched.
        let mut c = Canvas::new(32, 32, [255, 255, 255, 255]);
        c.fill(
            &rect(4.0, 6.0, 12.0, 10.0),
            &Affine::IDENTITY,
            [200, 30, 10, 255],
            1.0,
            full,
        );
        for y in 0..32 {
            for x in 0..32 {
                let inside = (4..12).contains(&x) && (6..10).contains(&y);
                let want = if inside {
                    pack_premul(200, 30, 10, 255)
                } else {
                    0xFFFF_FFFF
                };
                assert_eq!(c.px[y * 32 + x], want, "aligned rect at {x},{y}");
            }
        }
        // Half-alpha black over white: 127/128 grey, alpha stays opaque.
        let mut c = Canvas::new(8, 8, [255, 255, 255, 255]);
        c.fill(
            &rect(2.0, 2.0, 6.0, 6.0),
            &Affine::IDENTITY,
            [0, 0, 0, 255],
            0.5,
            full,
        );
        assert_eq!(c.px[0], 0xFFFF_FFFF);
        let p = c.px[3 * 8 + 3];
        assert_eq!(p >> 24, 255);
        for ch in 0..3 {
            let v = (p >> (ch * 8)) & 0xFF;
            assert!(
                (126..=128).contains(&v),
                "50% black over white: channel {ch} = {v}"
            );
        }
        // Non-zero winding fills a ring with both rects wound the same way;
        // even-odd leaves the inner rect untouched.
        for (rule, hole) in [(FillRule::NonZero, false), (FillRule::EvenOdd, true)] {
            let mut outer = Path::new(rule);
            for &(x, y) in &[(0.0f32, 0.0f32), (16.0, 0.0), (16.0, 16.0), (0.0, 16.0)] {
                if x == 0.0 && y == 0.0 {
                    outer.move_to(x, y);
                } else {
                    outer.line_to(x, y);
                }
            }
            outer.close();
            outer.move_to(4.0, 4.0);
            outer.line_to(12.0, 4.0);
            outer.line_to(12.0, 12.0);
            outer.line_to(4.0, 12.0);
            outer.close();
            let mut c = Canvas::new(16, 16, [255, 255, 255, 255]);
            c.fill(&outer, &Affine::IDENTITY, [0, 0, 0, 255], 1.0, full);
            assert_eq!(c.px[2 * 16 + 2], 0xFF00_0000, "{rule:?}: ring is filled");
            assert_eq!(
                c.px[8 * 16 + 8],
                if hole { 0xFFFF_FFFF } else { 0xFF00_0000 },
                "{rule:?}: inner rect"
            );
        }
        // Clip restricts the affected area.
        let mut c = Canvas::new(16, 16, [255, 255, 255, 255]);
        c.fill(
            &rect(0.0, 0.0, 16.0, 16.0),
            &Affine::IDENTITY,
            [0, 0, 0, 255],
            1.0,
            Rect::new(2.0, 2.0, 6.0, 6.0),
        );
        assert_eq!(c.px[0], 0xFFFF_FFFF);
        assert_eq!(c.px[3 * 16 + 3], 0xFF00_0000);
        assert_eq!(c.px[6 * 16 + 6], 0xFFFF_FFFF);
        // Degenerate inputs are no-ops.
        let before = c.px.clone();
        c.fill(
            &rect(1.0, 1.0, 5.0, 5.0),
            &Affine::IDENTITY,
            [1, 2, 3, 0],
            1.0,
            full,
        );
        c.fill(
            &rect(1.0, 1.0, 5.0, 5.0),
            &Affine::IDENTITY,
            [1, 2, 3, 255],
            0.0,
            full,
        );
        c.fill(
            &Path::default(),
            &Affine::IDENTITY,
            [1, 2, 3, 255],
            1.0,
            full,
        );
        assert_eq!(c.px, before);
    }
}
