//! PDF content stream interpreter: turns a page into a drawable scene made of
//! filled paths (text becomes outlines), vector art and images.

use super::font::FontData;
use super::parse::{parse_obj, Dict, DictExt, Doc, Lexer, Obj, Page, Stream};
use super::SceneImage;
use crate::pdf::{map_rect, Draw, Scene};
use crate::raster::{Affine, FillRule, Path, Pixmap, Pt, Rect, Rgba};
use ab_glyph::Font as _;
use std::collections::HashMap;
use std::sync::Arc;

pub fn build_scene(doc: &Arc<Doc>, page: &Page) -> Result<Scene, String> {
    let mut data: Vec<u8> = Vec::new();
    if page.contents.is_empty() {
        return Err("page has no content".into());
    }
    for stream in &page.contents {
        if let Ok(d) = doc.decode_filters(&stream.dict, &stream.data) {
            data.extend_from_slice(&d);
            data.push(b'\n');
        }
    }
    let mut interp = Interp::new(doc, page);
    interp.run(&data, 0);
    Ok(interp.scene)
}

/// One mapped character (or one glyph carrying a multi-character `/ToUnicode`
/// expansion) captured by the text-only interpreter. All coordinates are in
/// display page units: the same space as `Pdf::page_size` and the viewer's
/// page rectangle, rotated as the page is shown.
#[derive(Clone, Copy, Debug, Default)]
pub struct TextChar {
    /// Advance box of the glyph as `[x0, y0, x1, y1]`.
    pub rect: [f32; 4],
    /// Baseline point where the glyph starts.
    #[allow(dead_code)]
    pub origin: [f32; 2],
    /// Baseline point where the glyph's advance ends.
    #[allow(dead_code)]
    pub end: [f32; 2],
}

/// A run of Unicode text produced by one string operand of a text-show
/// operator (`Tj`, `TJ`, `'` or `"`), in display page coordinates.
#[derive(Clone, Debug, Default)]
pub struct TextSpan {
    /// Decoded text, in the order the glyphs are drawn. Unmapped codes are
    /// omitted (their advance still moves the pen).
    pub text: String,
    /// One entry per character of `text`, parallel to its `chars()`.
    pub chars: Vec<TextChar>,
    /// Bounding box of the whole run `[x0, y0, x1, y1]` in display units.
    pub rect: [f32; 4],
    /// Baseline point where the first mapped glyph starts.
    pub baseline_start: [f32; 2],
    /// Pen position after the last mapped glyph's advance.
    pub baseline_end: [f32; 2],
    /// Unit vector of the reading direction in display space.
    pub dir: [f32; 2],
    /// Font size in display units (em height of the drawn text).
    pub size: f32,
    /// Identifies the show operator that produced the run; every string piece
    /// of one `TJ` array shares the same id.
    pub op: u32,
}

/// Text-only pass over a page: decodes text-show operators to Unicode and
/// measures each run's advance box, without building glyph outlines or
/// decoding images. Used by in-document search.
///
/// Returns runs in display page coordinates. Pages without content, or whose
/// streams cannot be decoded (malformed, encrypted with an unknown key),
/// yield an empty list rather than an error.
pub(crate) fn extract_text(doc: &Arc<Doc>, page: &Page) -> Result<Vec<TextSpan>, String> {
    let mut data: Vec<u8> = Vec::new();
    for stream in &page.contents {
        if let Ok(d) = doc.decode_filters(&stream.dict, &stream.data) {
            data.extend_from_slice(&d);
            data.push(b'\n');
        }
    }
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let display_from_scene = super::scene_from_display(page)
        .invert()
        .unwrap_or(Affine::IDENTITY);
    let mut interp = Interp::new(doc, page);
    interp.text_only = true;
    interp.display_from_scene = display_from_scene;
    interp.run(&data, 0);
    Ok(std::mem::take(&mut interp.spans))
}

#[derive(Clone)]
struct State {
    ctm: Affine,
    clip: Rect,
    font: Option<Arc<FontData>>,
    fsize: f32,
    tc: f32,
    tw: f32,
    th: f32,
    tl: f32,
    ts: f32,
    tr: i32,
    tm: Affine,
    tlm: Affine,
    fill: Rgba,
    stroke: Rgba,
    /// Colour space named by the last `cs` / `CS` operator. Needed because
    /// `1 scn` only means white in DeviceGray: in a Separation space it is full
    /// spot ink, i.e. black.
    fill_cs: crate::pdf::parse::ColorSpace,
    stroke_cs: crate::pdf::parse::ColorSpace,
    fill_alpha: f32,
    stroke_alpha: f32,
    lw: f32,
}

struct Interp<'a> {
    doc: &'a Doc,
    page: &'a Page,
    scene: Scene,
    state: State,
    stack: Vec<State>,
    path: Path,
    pending_clip: Option<Path>,
    resources: Vec<Dict>,
    fonts: HashMap<String, Option<Arc<FontData>>>,
    images: HashMap<usize, u32>,
    depth: u32,
    /// Text-capture mode: skip all painting, record Unicode runs instead.
    text_only: bool,
    /// Display units <- scene/page units (inverse of the page rotation).
    display_from_scene: Affine,
    spans: Vec<TextSpan>,
    /// Incremented once per text-show operator so runs from separate `Tj`s
    /// can be told apart from pieces of one `TJ` array.
    op_seq: u32,
}

impl<'a> Interp<'a> {
    fn new(doc: &'a Doc, page: &'a Page) -> Self {
        let clip = Rect::new(0.0, 0.0, page.media.width(), page.media.height());
        let state = State {
            ctm: page.user_to_page,
            clip,
            font: None,
            fsize: 0.0,
            tc: 0.0,
            tw: 0.0,
            th: 1.0,
            tl: 0.0,
            ts: 0.0,
            tr: 0,
            tm: Affine::IDENTITY,
            tlm: Affine::IDENTITY,
            fill: [0, 0, 0, 255],
            stroke: [0, 0, 0, 255],
            fill_cs: crate::pdf::parse::ColorSpace::Gray,
            stroke_cs: crate::pdf::parse::ColorSpace::Gray,
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            lw: 1.0,
        };
        Self {
            doc,
            page,
            scene: Scene {
                draws: Vec::new(),
                images: Vec::new(),
            },
            state,
            stack: Vec::new(),
            path: Path::new(FillRule::NonZero),
            pending_clip: None,
            resources: vec![page.resources.clone()],
            fonts: HashMap::new(),
            images: HashMap::new(),
            depth: 0,
            text_only: false,
            display_from_scene: Affine::IDENTITY,
            spans: Vec::new(),
            op_seq: 0,
        }
    }

    fn resources(&self) -> &Dict {
        self.resources.last().unwrap_or(&self.page.resources)
    }

    fn run(&mut self, data: &[u8], depth: u32) {
        if depth > 12 {
            return;
        }
        self.depth = depth;
        let mut pos = 0usize;
        let mut operands: Vec<Obj> = Vec::new();
        while pos < data.len() {
            let mut lx = Lexer::new(data, pos);
            lx.skip_ws();
            pos = lx.pos;
            if pos >= data.len() {
                break;
            }
            let c = data[pos];
            let starts_value = c.is_ascii_digit()
                || c == b'+'
                || c == b'-'
                || c == b'.'
                || c == b'/'
                || c == b'('
                || c == b'['
                || c == b'<';
            if starts_value {
                match parse_obj(data, pos, 0) {
                    Some((o, np)) if np > pos => {
                        operands.push(o);
                        pos = np;
                    }
                    _ => pos += 1,
                }
                continue;
            }
            if c.is_ascii_alphabetic() || c == b'*' || c == b'\'' || c == b'"' {
                let start = pos;
                while pos < data.len() {
                    let ch = data[pos];
                    if ch.is_ascii_alphanumeric() || ch == b'*' || ch == b'\'' || ch == b'"' {
                        pos += 1;
                    } else {
                        break;
                    }
                }
                let op: Vec<u8> = data[start..pos].to_vec();
                if op == b"BI" {
                    pos = self.inline_image(data, pos);
                    operands.clear();
                    continue;
                }
                self.exec(&op, &operands);
                operands.clear();
                continue;
            }
            pos += 1;
        }
    }

    fn exec(&mut self, op: &[u8], args: &[Obj]) {
        let n = |i: usize| -> f32 { args.get(i).and_then(|o| o.as_num()).unwrap_or(0.0) };
        // In text-capture mode path construction and painting are dead work:
        // none of these operators changes the graphics or text state that
        // affects where the next glyph lands.
        if self.text_only
            && matches!(
                op,
                b"m" | b"l"
                    | b"c"
                    | b"v"
                    | b"y"
                    | b"h"
                    | b"re"
                    | b"f"
                    | b"F"
                    | b"f*"
                    | b"S"
                    | b"s"
                    | b"B"
                    | b"B*"
                    | b"b"
                    | b"b*"
                    | b"n"
                    | b"W"
                    | b"W*"
                    | b"w"
                    | b"sh"
            )
        {
            return;
        }
        match op {
            b"q" => {
                self.stack.push(self.state.clone());
                if self.stack.len() > 256 {
                    self.stack.remove(0);
                }
            }
            b"Q" => {
                if let Some(s) = self.stack.pop() {
                    self.state = s;
                }
            }
            b"cm" => {
                let m = Affine::new(n(0), n(1), n(2), n(3), n(4), n(5));
                self.state.ctm = self.state.ctm.mul(m);
            }
            b"m" => {
                let p = self.state.ctm.apply(Pt::new(n(0), n(1)));
                self.path.move_to(p.x, p.y);
            }
            b"l" => {
                let p = self.state.ctm.apply(Pt::new(n(0), n(1)));
                self.path.line_to(p.x, p.y);
            }
            b"c" => {
                let c1 = self.state.ctm.apply(Pt::new(n(0), n(1)));
                let c2 = self.state.ctm.apply(Pt::new(n(2), n(3)));
                let p = self.state.ctm.apply(Pt::new(n(4), n(5)));
                self.path.cubic_to(c1.x, c1.y, c2.x, c2.y, p.x, p.y);
            }
            b"v" => {
                // First control point is the current point.
                let cur = self.path.current_point();
                let c2 = self.state.ctm.apply(Pt::new(n(0), n(1)));
                let p = self.state.ctm.apply(Pt::new(n(2), n(3)));
                self.path.cubic_to(cur.x, cur.y, c2.x, c2.y, p.x, p.y);
            }
            b"y" => {
                // Second control point is the current point.
                let cur = self.path.current_point();
                let c1 = self.state.ctm.apply(Pt::new(n(0), n(1)));
                let p = self.state.ctm.apply(Pt::new(n(2), n(3)));
                self.path.cubic_to(c1.x, c1.y, cur.x, cur.y, p.x, p.y);
            }
            b"h" => self.path.close(),
            b"re" => {
                let x = n(0);
                let y = n(1);
                let w = n(2);
                let hh = n(3);
                let p0 = self.state.ctm.apply(Pt::new(x, y));
                let p1 = self.state.ctm.apply(Pt::new(x + w, y));
                let p2 = self.state.ctm.apply(Pt::new(x + w, y + hh));
                let p3 = self.state.ctm.apply(Pt::new(x, y + hh));
                self.path.move_to(p0.x, p0.y);
                self.path.line_to(p1.x, p1.y);
                self.path.line_to(p2.x, p2.y);
                self.path.line_to(p3.x, p3.y);
                self.path.close();
            }
            b"f" | b"F" | b"f*" => {
                let rule = if op == b"f*" {
                    FillRule::EvenOdd
                } else {
                    FillRule::NonZero
                };
                self.apply_clip();
                self.fill_path(rule);
            }
            b"S" | b"s" => {
                if op == b"s" {
                    self.path.close();
                }
                self.apply_clip();
                let stroke = self.stroke_outline();
                let clip = self.current_clip();
                let alpha = self.state.stroke_alpha;
                let color = self.state.stroke;
                self.push_fill(stroke, color, alpha, clip);
                self.path = Path::new(FillRule::NonZero);
            }
            b"B" | b"B*" | b"b" | b"b*" => {
                if op == b"b" || op == b"b*" {
                    self.path.close();
                }
                let rule = if op == b"B*" || op == b"b*" {
                    FillRule::EvenOdd
                } else {
                    FillRule::NonZero
                };
                self.apply_clip();
                let stroke = self.stroke_outline();
                let mut fill_path = self.path.clone();
                fill_path.rule = rule;
                let (color, alpha, clip) =
                    (self.state.fill, self.state.fill_alpha, self.state.clip);
                self.push_fill(fill_path, color, alpha, clip);
                let (color, alpha) = (self.state.stroke, self.state.stroke_alpha);
                self.push_fill(stroke, color, alpha, clip);
                self.path = Path::new(FillRule::NonZero);
                self.pending_clip = None;
            }
            b"n" => {
                self.apply_clip();
                self.path = Path::new(FillRule::NonZero);
            }
            b"W" | b"W*" => {
                let mut p = self.path.clone();
                p.rule = if op == b"W*" {
                    FillRule::EvenOdd
                } else {
                    FillRule::NonZero
                };
                self.pending_clip = Some(p);
            }
            b"w" => self.state.lw = n(0).abs().max(0.02),
            b"BT" => {
                self.state.tm = Affine::IDENTITY;
                self.state.tlm = Affine::IDENTITY;
            }
            b"ET" => {}
            b"Tf" => {
                let name = args
                    .first()
                    .and_then(|o| o.as_name())
                    .unwrap_or("")
                    .to_string();
                self.state.fsize = n(1);
                self.state.font = self.load_font(&name);
            }
            b"Td" => {
                self.state.tlm = self.state.tlm.mul(Affine::translate(n(0), n(1)));
                self.state.tm = self.state.tlm;
            }
            b"TD" => {
                self.state.tl = -n(1);
                self.state.tlm = self.state.tlm.mul(Affine::translate(n(0), n(1)));
                self.state.tm = self.state.tlm;
            }
            b"Tm" => {
                let m = Affine::new(n(0), n(1), n(2), n(3), n(4), n(5));
                self.state.tlm = m;
                self.state.tm = m;
            }
            b"T*" => {
                let tl = self.state.tl;
                self.state.tlm = self.state.tlm.mul(Affine::translate(0.0, -tl));
                self.state.tm = self.state.tlm;
            }
            b"TL" => self.state.tl = n(0),
            b"Tc" => self.state.tc = n(0),
            b"Tw" => self.state.tw = n(0),
            b"Tz" => self.state.th = n(0) / 100.0,
            b"Ts" => self.state.ts = n(0),
            b"Tr" => self.state.tr = n(0) as i32,
            b"Tj" => {
                self.op_seq = self.op_seq.wrapping_add(1);
                if let Some(s) = args.first().and_then(|o| o.as_bytes()) {
                    let s = s.to_vec();
                    self.show_text(&s);
                }
            }
            b"TJ" => {
                self.op_seq = self.op_seq.wrapping_add(1);
                if let Some(items) = args.first().and_then(|o| o.as_array()) {
                    let items = items.to_vec();
                    for item in items {
                        match item {
                            Obj::Str(s) => self.show_text(&s),
                            Obj::Int(i) => self.shift_text(-(i as f32) / 1000.0),
                            Obj::Real(r) => self.shift_text(-r / 1000.0),
                            _ => {}
                        }
                    }
                }
            }
            b"'" => {
                self.op_seq = self.op_seq.wrapping_add(1);
                let tl = self.state.tl;
                self.state.tlm = self.state.tlm.mul(Affine::translate(0.0, -tl));
                self.state.tm = self.state.tlm;
                if let Some(s) = args.first().and_then(|o| o.as_bytes()) {
                    let s = s.to_vec();
                    self.show_text(&s);
                }
            }
            b"\"" => {
                self.op_seq = self.op_seq.wrapping_add(1);
                self.state.tw = n(0);
                self.state.tc = n(1);
                let tl = self.state.tl;
                self.state.tlm = self.state.tlm.mul(Affine::translate(0.0, -tl));
                self.state.tm = self.state.tlm;
                if let Some(s) = args.get(2).and_then(|o| o.as_bytes()) {
                    let s = s.to_vec();
                    self.show_text(&s);
                }
            }
            b"g" => {
                let v = (n(0).clamp(0.0, 1.0) * 255.0) as u8;
                self.state.fill = [v, v, v, 255];
            }
            b"G" => {
                let v = (n(0).clamp(0.0, 1.0) * 255.0) as u8;
                self.state.stroke = [v, v, v, 255];
            }
            b"rg" => self.state.fill = rgb(n(0), n(1), n(2)),
            b"RG" => self.state.stroke = rgb(n(0), n(1), n(2)),
            b"k" => self.state.fill = cmyk(n(0), n(1), n(2), n(3)),
            b"K" => self.state.stroke = cmyk(n(0), n(1), n(2), n(3)),
            b"cs" | b"CS" => {
                let name = args
                    .first()
                    .and_then(|o| o.as_name())
                    .unwrap_or("")
                    .to_string();
                let cs = self.load_colorspace(&name);
                match (op, cs) {
                    (b"cs", Some(cs)) => self.state.fill_cs = cs,
                    (b"CS", Some(cs)) => self.state.stroke_cs = cs,
                    _ => {}
                }
            }
            b"sc" | b"scn" => {
                let nums: Vec<f32> = args.iter().filter_map(|o| o.as_num()).collect();
                if !nums.is_empty() {
                    self.state.fill = self.state.fill_cs.to_rgba(&nums);
                }
            }
            b"SC" | b"SCN" => {
                let nums: Vec<f32> = args.iter().filter_map(|o| o.as_num()).collect();
                if !nums.is_empty() {
                    self.state.stroke = self.state.stroke_cs.to_rgba(&nums);
                }
            }
            b"gs" => {
                let name = args
                    .first()
                    .and_then(|o| o.as_name())
                    .unwrap_or("")
                    .to_string();
                self.apply_gs(&name);
            }
            b"Do" => {
                let name = args
                    .first()
                    .and_then(|o| o.as_name())
                    .unwrap_or("")
                    .to_string();
                self.do_xobject(&name);
            }
            b"sh" => {}
            b"d0" | b"d1" | b"BDC" | b"BMC" | b"EMC" | b"MP" | b"DP" | b"BX" | b"EX" => {}
            _ => {}
        }
    }

    fn load_colorspace(&self, name: &str) -> Option<crate::pdf::parse::ColorSpace> {
        use crate::pdf::parse::ColorSpace;
        match name {
            "DeviceGray" | "G" | "CalGray" => return Some(ColorSpace::Gray),
            "DeviceRGB" | "RGB" | "CalRGB" => return Some(ColorSpace::Rgb),
            "DeviceCMYK" | "CMYK" => return Some(ColorSpace::Cmyk),
            "Pattern" => return None,
            _ => {}
        }
        let dict = self.resource_dict("ColorSpace")?;
        let obj = dict.dget(name)?;
        let resolved = self.doc.resolve(obj);
        Some(ColorSpace::from_obj(self.doc, &Some(resolved)))
    }

    fn apply_gs(&mut self, name: &str) {
        let gs = self.resource_dict("ExtGState");
        let dict = match gs.and_then(|d| d.dget(name).map(|o| self.doc.resolve(o))) {
            Some(Obj::Dict(d)) => d,
            _ => return,
        };
        if let Some(ca) = dict.num("ca") {
            self.state.fill_alpha = ca.clamp(0.0, 1.0);
        }
        if let Some(ca) = dict.num("CA") {
            self.state.stroke_alpha = ca.clamp(0.0, 1.0);
        }
        if let Some(lw) = dict.num("LW") {
            self.state.lw = lw.abs().max(0.02);
        }
    }

    fn resource_dict(&self, category: &str) -> Option<Dict> {
        let res = self.resources();
        let obj = res.dget(category)?;
        let resolved = self.doc.resolve(obj);
        resolved.as_dict().cloned()
    }

    fn load_font(&mut self, name: &str) -> Option<Arc<FontData>> {
        let fonts = self.resource_dict("Font");
        // Indirect font objects are keyed by object number so a form XObject
        // with its own `/Font` resources cannot collide with the page's font
        // that happens to use the same local name (`/F1`).
        let key = match fonts.as_ref().and_then(|d| d.dget(name)) {
            Some(Obj::Ref(n)) => format!("#{n}"),
            _ => format!("name:{name}"),
        };
        if let Some(cached) = self.fonts.get(&key) {
            return cached.clone();
        }
        let entry = fonts.and_then(|d| d.dget(name).map(|o| self.doc.resolve(o)));
        let font = match entry {
            Some(Obj::Dict(dict)) => {
                if dict.name("Subtype") == Some("Type3") {
                    None
                } else {
                    Some(FontData::load(self.doc, &dict))
                }
            }
            _ => None,
        };
        self.fonts.insert(key, font.clone());
        font
    }

    fn current_clip(&self) -> Rect {
        self.state.clip
    }

    fn apply_clip(&mut self) {
        let pending = match self.pending_clip.take() {
            Some(p) => p,
            None => return,
        };
        // Paths are already stored in scene space (every point went through the
        // CTM when the operator ran), so the clip bounds must not be mapped
        // again: doing that flipped the clip to the opposite corner of the page
        // whenever the page transform was not the identity, which silently
        // deleted every figure drawn inside a `W n` clip.
        let bounds = pending.bounds();
        if !bounds.is_empty() {
            self.state.clip = self.state.clip.intersect(&bounds);
        }
    }

    fn fill_path(&mut self, rule: FillRule) {
        let mut path = self.path.clone();
        path.rule = rule;
        let color = self.state.fill;
        let alpha = self.state.fill_alpha;
        let clip = self.state.clip;
        self.push_fill(path, color, alpha, clip);
        self.path = Path::new(FillRule::NonZero);
    }

    fn push_fill(&mut self, path: Path, color: Rgba, alpha: f32, clip: Rect) {
        if path.is_empty() || alpha <= 0.0 || color[3] == 0 {
            return;
        }
        let bounds = path.bounds();
        if bounds.is_empty() {
            return;
        }
        self.scene.draws.push(Draw::Fill {
            path: Arc::new(path),
            color,
            alpha,
            clip,
            bounds,
        });
    }

    fn stroke_outline(&self) -> Path {
        stroke_path(&self.path, self.state.lw.max(0.05))
    }

    fn shift_text(&mut self, tx: f32) {
        let th = self.state.th;
        let fsize = self.state.fsize;
        self.state.tm = self.state.tm.mul(Affine::translate(tx * fsize * th, 0.0));
    }

    fn show_text(&mut self, bytes: &[u8]) {
        if self.text_only {
            self.capture_text(bytes);
            return;
        }
        let font = match self.state.font.clone() {
            Some(f) => f,
            None => return,
        };
        if self.state.fsize.abs() < 0.01 {
            return;
        }
        let tr = self.state.tr;
        let fsize = self.state.fsize;
        let th = self.state.th;
        let upem = font.upem;
        let two_byte = font.two_byte;
        let mut codes: Vec<u32> = Vec::new();
        if two_byte {
            let mut i = 0;
            while i + 1 < bytes.len() {
                codes.push(u16::from_be_bytes([bytes[i], bytes[i + 1]]) as u32);
                i += 2;
            }
        } else {
            codes.extend(bytes.iter().map(|&b| b as u32));
        }
        let scale = fsize / upem;
        for code in codes {
            let adv = font.advance(code) / 1000.0 * fsize;
            if tr != 3 && tr != 7 {
                let tm = self.state.tm;
                let glyph_m = self
                    .state
                    .ctm
                    .mul(tm)
                    .mul(Affine::translate(0.0, self.state.ts))
                    .mul(Affine::scale(th * scale, scale));
                if let Some(path) = font.glyph_path(code, &glyph_m) {
                    let bounds = path.bounds();
                    if !bounds.is_empty() {
                        let color = self.state.fill;
                        let alpha = self.state.fill_alpha;
                        let clip = self.state.clip;
                        self.scene.draws.push(Draw::Fill {
                            path: Arc::new(path),
                            color,
                            alpha,
                            clip,
                            bounds,
                        });
                    }
                }
            }
            let mut tx = adv * th;
            if !two_byte && code == 32 {
                tx += self.state.tw * th;
            }
            tx += self.state.tc * th;
            self.state.tm = self.state.tm.mul(Affine::translate(tx, 0.0));
        }
    }

    /// Text-capture counterpart of `show_text`. It mirrors the renderer's
    /// pen movement exactly (widths, horizontal scaling, Tc/Tw spacing, text
    /// rise) but decodes each code to Unicode and records the advance box of
    /// every mapped glyph instead of building outlines.
    fn capture_text(&mut self, bytes: &[u8]) {
        let font = match self.state.font.clone() {
            Some(f) => f,
            None => return,
        };
        let fsize = self.state.fsize;
        if !fsize.is_finite() || fsize.abs() < 0.01 {
            return;
        }
        let th = self.state.th;
        let tc = self.state.tc;
        let tw = self.state.tw;
        let ts = self.state.ts;
        let upem = font.upem;
        let two_byte = font.two_byte;
        let mut codes: Vec<u32> = Vec::with_capacity(if two_byte {
            bytes.len() / 2
        } else {
            bytes.len()
        });
        if two_byte {
            let mut i = 0;
            while i + 1 < bytes.len() {
                codes.push(u16::from_be_bytes([bytes[i], bytes[i + 1]]) as u32);
                i += 2;
            }
        } else {
            codes.extend(bytes.iter().map(|&b| b as u32));
        }
        // Approximate glyph box height from the face's ascender/descender,
        // clamped so a font with odd metrics still gets a sensible box.
        let mut asc_ratio = font.face.ascent_unscaled() / upem;
        let mut desc_ratio = -font.face.descent_unscaled() / upem;
        if !asc_ratio.is_finite() || asc_ratio <= 0.0 {
            asc_ratio = 0.8;
        }
        if !desc_ratio.is_finite() || desc_ratio <= 0.0 {
            desc_ratio = 0.2;
        }
        let asc_ratio = asc_ratio.clamp(0.6, 1.2);
        let desc_ratio = desc_ratio.clamp(0.05, 0.5);
        let y_top = ts + asc_ratio * fsize;
        let y_bot = ts - desc_ratio * fsize;
        let (y0, y1) = if y_top >= y_bot {
            (y_bot, y_top)
        } else {
            (y_top, y_bot)
        };
        // Direction the pen travels in display space (handles mirrored text
        // drawn with a negative horizontal scale or font size).
        let flow = if fsize * th >= 0.0 { 1.0f32 } else { -1.0f32 };
        let mut span = TextSpan {
            op: self.op_seq,
            ..Default::default()
        };
        let mut bbox: Option<Rect> = None;
        let mut text_buf = String::new();
        let mut first = true;
        for code in codes {
            let mut w = font.advance(code) / 1000.0 * fsize * th;
            if !w.is_finite() {
                w = 0.0;
            }
            let mut step = w;
            if !two_byte && code == 32 {
                step += tw * th;
            }
            step += tc * th;
            if !step.is_finite() {
                step = w;
            }
            let tm = self.state.tm;
            let m = self.display_from_scene.mul(self.state.ctm).mul(tm);
            let sx = (m.a * m.a + m.b * m.b).sqrt();
            let sy = (m.c * m.c + m.d * m.d).sqrt();
            let usable = m.a.is_finite()
                && m.b.is_finite()
                && m.c.is_finite()
                && m.d.is_finite()
                && m.e.is_finite()
                && m.f.is_finite()
                && sx > 1e-6
                && sy > 1e-6;
            if usable {
                text_buf.clear();
                if font.push_unicode(code, &mut text_buf) {
                    let (x0, x1) = if w >= 0.0 { (0.0, w) } else { (w, 0.0) };
                    let r = map_rect(&Rect::new(x0, y0, x1, y1), &m);
                    let origin = m.apply(Pt::new(0.0, ts));
                    let end = m.apply(Pt::new(w, ts));
                    let rect = [r.x0, r.y0, r.x1, r.y1];
                    let origin_arr = [origin.x, origin.y];
                    let end_arr = [end.x, end.y];
                    let dir = [m.a / sx * flow, m.b / sx * flow];
                    let finite = rect.iter().all(|v| v.is_finite())
                        && origin_arr.iter().all(|v| v.is_finite())
                        && end_arr.iter().all(|v| v.is_finite())
                        && dir.iter().all(|v| v.is_finite());
                    if finite {
                        for ch in text_buf.chars() {
                            span.text.push(ch);
                            span.chars.push(TextChar {
                                rect,
                                origin: origin_arr,
                                end: end_arr,
                            });
                        }
                        if first {
                            span.baseline_start = origin_arr;
                            span.dir = dir;
                            span.size = fsize.abs() * sy;
                            first = false;
                        }
                        if !r.is_empty() {
                            bbox = Some(match bbox {
                                Some(b) => Rect::new(
                                    b.x0.min(r.x0),
                                    b.y0.min(r.y0),
                                    b.x1.max(r.x1),
                                    b.y1.max(r.y1),
                                ),
                                None => r,
                            });
                        }
                        span.baseline_end = end_arr;
                    }
                }
            }
            if step != 0.0 {
                self.state.tm = self.state.tm.mul(Affine::translate(step, 0.0));
            }
        }
        if !span.text.is_empty() {
            let b = bbox.unwrap_or_else(|| {
                Rect::new(
                    span.baseline_start[0],
                    span.baseline_start[1],
                    span.baseline_start[0],
                    span.baseline_start[1],
                )
            });
            span.rect = [b.x0, b.y0, b.x1, b.y1];
            self.spans.push(span);
        }
    }

    fn do_xobject(&mut self, name: &str) {
        if self.depth > 10 {
            return;
        }
        let xobjects = match self.resource_dict("XObject") {
            Some(d) => d,
            None => return,
        };
        let obj = match xobjects.dget(name) {
            Some(o) => self.doc.resolve(o),
            None => return,
        };
        let stream = match obj.as_stream() {
            Some(s) => s.clone(),
            None => return,
        };
        match stream.dict.name("Subtype").unwrap_or("") {
            "Image" => {
                // Text extraction never decodes pixels.
                if !self.text_only {
                    self.draw_image_xobject(&stream);
                }
            }
            "Form" => self.draw_form(&stream),
            _ => {}
        }
    }

    fn draw_form(&mut self, stream: &Arc<Stream>) {
        let data = match self.doc.decode_filters(&stream.dict, &stream.data) {
            Ok(d) => d,
            Err(_) => return,
        };
        // A form runs in its own graphics state: colours, fonts, line width
        // and text state must not leak back into the page.
        let saved_state = self.state.clone();
        let saved_path = std::mem::replace(&mut self.path, Path::new(FillRule::NonZero));
        if let Some(matrix) = stream.dict.arr("Matrix") {
            let v: Vec<f32> = matrix.iter().filter_map(|o| o.as_num()).collect();
            if v.len() >= 6 {
                self.state.ctm = saved_state
                    .ctm
                    .mul(Affine::new(v[0], v[1], v[2], v[3], v[4], v[5]));
            }
        }
        if let Some(bbox) = stream.dict.arr("BBox") {
            let v: Vec<f32> = bbox.iter().filter_map(|o| o.as_num()).collect();
            if v.len() >= 4 {
                let m = self.state.ctm;
                let p0 = m.apply(Pt::new(v[0], v[1]));
                let p1 = m.apply(Pt::new(v[2], v[3]));
                let r = Rect::new(
                    p0.x.min(p1.x),
                    p0.y.min(p1.y),
                    p0.x.max(p1.x),
                    p0.y.max(p1.y),
                );
                self.state.clip = saved_state.clip.intersect(&r);
            }
        }
        let resources = stream
            .dict
            .dget("Resources")
            .map(|o| self.doc.resolve(o))
            .and_then(|o| o.as_dict().cloned())
            .unwrap_or_else(|| self.resources().clone());
        self.resources.push(resources);
        self.depth += 1;
        self.run(&data, self.depth);
        self.depth -= 1;
        self.resources.pop();
        self.state = saved_state;
        self.path = saved_path;
    }

    fn draw_image_xobject(&mut self, stream: &Arc<Stream>) {
        // Stencil masks use the current fill colour and are cheap to rebuild,
        // so they skip the colour-keyed image cache.
        let stencil = stream
            .dict
            .dget("ImageMask")
            .and_then(|o| o.as_bool())
            .unwrap_or(false);
        let index = if stencil {
            match self.doc.decode_stencil_mask(stream, self.state.fill) {
                Ok(pix) => {
                    let idx = self.scene.images.len() as u32;
                    self.scene.images.push(Arc::new(SceneImage {
                        pix: Arc::new(pix),
                        alpha: 1.0,
                        mask: None,
                    }));
                    idx
                }
                Err(_) => u32::MAX,
            }
        } else {
            let key = Arc::as_ptr(stream) as usize;
            match self.images.get(&key) {
                Some(i) => *i,
                None => {
                    let mut pix = match self.doc.decode_image_stream(stream) {
                        Ok(p) => p,
                        Err(_) => {
                            // Remember failures so a page does not retry them.
                            self.images.insert(key, u32::MAX);
                            return;
                        }
                    };
                    let mask = self.load_mask(&stream.dict);
                    // A masked image may be stored pre-composited over `/Matte`.
                    if let Some(m) = &mask {
                        if let Some(sm) = self
                            .doc
                            .rget(&stream.dict, "SMask")
                            .and_then(|o| o.as_stream().map(|s| s.dict.clone()))
                        {
                            self.doc.unmatte(&sm, &mut pix, m);
                        }
                    }
                    let alpha = stream.dict.num("CA").unwrap_or(1.0).clamp(0.0, 1.0);
                    let idx = self.scene.images.len() as u32;
                    self.scene.images.push(Arc::new(SceneImage {
                        pix: Arc::new(pix),
                        alpha,
                        mask,
                    }));
                    self.images.insert(key, idx);
                    idx
                }
            }
        };
        if index == u32::MAX {
            return;
        }
        let unit = self
            .state
            .ctm
            .mul(Affine::new(1.0, 0.0, 0.0, -1.0, 0.0, 1.0));
        let bounds = map_rect(&Rect::new(0.0, 0.0, 1.0, 1.0), &unit);
        let alpha = self.state.fill_alpha;
        let clip = self.state.clip;
        self.scene.draws.push(Draw::Image {
            index,
            unit,
            alpha,
            clip,
            bounds,
        });
    }

    fn load_mask(&mut self, dict: &Dict) -> Option<Arc<Pixmap>> {
        let smask = self.doc.rget(dict, "SMask")?;
        let stream = smask.as_stream()?;
        let pix = self.doc.decode_soft_mask(stream).ok()?;
        Some(Arc::new(pix))
    }

    /// Inline image: `BI ... ID <data> EI`.
    fn inline_image(&mut self, data: &[u8], mut pos: usize) -> usize {
        let mut dict = Dict::new();
        let key_map = |k: &str| -> String {
            let full = match k {
                "W" => "Width",
                "H" => "Height",
                "CS" => "ColorSpace",
                "BPC" => "BitsPerComponent",
                "F" => "Filter",
                "DP" => "DecodeParms",
                "D" => "Decode",
                "IM" => "ImageMask",
                "I" => "Interpolate",
                "L" => "Length",
                other => other,
            };
            full.to_string()
        };
        // Read the dictionary up to "ID".
        loop {
            let mut lx = Lexer::new(data, pos);
            lx.skip_ws();
            pos = lx.pos;
            if pos >= data.len() {
                return pos;
            }
            if lx.starts_with(b"ID") {
                pos += 2;
                break;
            }
            if data[pos] == b'/' {
                let key = match parse_obj(data, pos, 0) {
                    Some((Obj::Name(n), np)) => {
                        pos = np;
                        n
                    }
                    _ => {
                        pos += 1;
                        continue;
                    }
                };
                let (value, np) = match parse_obj(data, pos, 0) {
                    Some(v) => v,
                    None => {
                        pos += 1;
                        continue;
                    }
                };
                pos = np;
                dict.insert(key_map(&key), value);
            } else {
                pos += 1;
            }
        }
        // One whitespace byte follows ID.
        if pos < data.len() && (data[pos] == b' ' || data[pos] == b'\n' || data[pos] == b'\r') {
            pos += 1;
        }
        // Find the terminating EI, which must be preceded by whitespace.
        let start = pos;
        let mut end = data.len();
        let mut i = start;
        while i + 1 < data.len() {
            if data[i] == b'E' && data[i + 1] == b'I' {
                let before_ok = i > start
                    && (data[i - 1] == b' '
                        || data[i - 1] == b'\n'
                        || data[i - 1] == b'\r'
                        || data[i - 1] == b'\t');
                let after_ok = i + 2 >= data.len() || !data[i + 2].is_ascii_alphanumeric();
                if before_ok && after_ok {
                    end = i;
                    break;
                }
            }
            i += 1;
        }
        if end <= start {
            return end;
        }
        if self.text_only {
            // Skip the inline image payload without decoding it.
            return if end + 2 < data.len() {
                end + 2
            } else {
                data.len()
            };
        }
        let raw = data[start..end].to_vec();
        let stream = Stream { dict, data: raw };
        let is_mask = stream
            .dict
            .dget("ImageMask")
            .and_then(|o| o.as_bool())
            .unwrap_or(false);
        let pix = match if is_mask {
            self.doc.decode_stencil_mask(&stream, self.state.fill)
        } else {
            self.doc.decode_image_stream(&stream)
        } {
            Ok(p) => p,
            Err(_) => {
                return if end + 2 < data.len() {
                    end + 2
                } else {
                    data.len()
                }
            }
        };
        let idx = self.scene.images.len() as u32;
        self.scene.images.push(Arc::new(SceneImage {
            pix: Arc::new(pix),
            alpha: 1.0,
            mask: None,
        }));
        let unit = self
            .state
            .ctm
            .mul(Affine::new(1.0, 0.0, 0.0, -1.0, 0.0, 1.0));
        let bounds = map_rect(&Rect::new(0.0, 0.0, 1.0, 1.0), &unit);
        let alpha = self.state.fill_alpha;
        let clip = self.state.clip;
        self.scene.draws.push(Draw::Image {
            index: idx,
            unit,
            alpha,
            clip,
            bounds,
        });
        if end + 2 < data.len() {
            end + 2
        } else {
            data.len()
        }
    }
}

fn rgb(r: f32, g: f32, b: f32) -> Rgba {
    [
        (r.clamp(0.0, 1.0) * 255.0) as u8,
        (g.clamp(0.0, 1.0) * 255.0) as u8,
        (b.clamp(0.0, 1.0) * 255.0) as u8,
        255,
    ]
}

fn cmyk(c: f32, m: f32, y: f32, k: f32) -> Rgba {
    let c = c.clamp(0.0, 1.0);
    let m = m.clamp(0.0, 1.0);
    let y = y.clamp(0.0, 1.0);
    let k = k.clamp(0.0, 1.0);
    [
        ((1.0 - c) * (1.0 - k) * 255.0) as u8,
        ((1.0 - m) * (1.0 - k) * 255.0) as u8,
        ((1.0 - y) * (1.0 - k) * 255.0) as u8,
        255,
    ]
}

/// Turn a fill path into a stroke outline (segments widened plus round joints).
fn stroke_path(path: &Path, width: f32) -> Path {
    let mut segs: Vec<(f32, f32, f32, f32)> = Vec::new();
    path.flatten(&Affine::IDENTITY, 0.3, &mut segs);
    let hw = (width * 0.5).max(0.03);
    let mut out = Path::new(FillRule::NonZero);
    let circle = |out: &mut Path, cx: f32, cy: f32| {
        let steps = 8;
        for i in 0..steps {
            let a = i as f32 / steps as f32 * std::f32::consts::TAU;
            let x = cx + hw * a.cos();
            let y = cy + hw * a.sin();
            if i == 0 {
                out.move_to(x, y);
            } else {
                out.line_to(x, y);
            }
        }
        out.close();
    };
    for (x0, y0, x1, y1) in segs {
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-5 {
            circle(&mut out, x0, y0);
            continue;
        }
        let (nx, ny) = (-dy / len * hw, dx / len * hw);
        out.move_to(x0 + nx, y0 + ny);
        out.line_to(x1 + nx, y1 + ny);
        out.line_to(x1 - nx, y1 - ny);
        out.line_to(x0 - nx, y0 - ny);
        out.close();
        circle(&mut out, x0, y0);
        circle(&mut out, x1, y1);
    }
    out
}
