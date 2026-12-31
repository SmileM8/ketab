//! PDF support: page scenes are built once, then rasterized per tile at the
//! exact zoom level, so text and vector art stay sharp at any magnification.

pub mod cff;
pub mod content;
pub mod crypt;
pub mod font;
pub mod parse;

use crate::raster::{Affine, Canvas, Path, Pixmap, Rect, Rgba};
use crate::search::SearchHit;
use crate::theme::RenderStyle;
use crate::toc::TocEntry;
use parse::{parse_obj, Dict, DictExt, Doc, Lexer, Obj, Page};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Fill colours this close to neutral (`max(r,g,b) - min(r,g,b)`) follow the
/// theme's paper/ink palette instead of keeping their original RGB.
const ACHROMATIC_TOLERANCE: u8 = 16;

pub struct SceneImage {
    pub pix: Arc<Pixmap>,
    pub alpha: f32,
    pub mask: Option<Arc<Pixmap>>,
}

pub enum Draw {
    Fill {
        path: Arc<Path>,
        color: Rgba,
        alpha: f32,
        clip: Rect,
        bounds: Rect,
    },
    Image {
        index: u32,
        unit: crate::raster::Affine,
        alpha: f32,
        clip: Rect,
        bounds: Rect,
    },
}

#[derive(Default)]
pub struct Scene {
    pub draws: Vec<Draw>,
    pub images: Vec<Arc<SceneImage>>,
}

/// Axis aligned bounds of a rectangle after a transform.
pub fn map_rect(r: &Rect, m: &Affine) -> Rect {
    if m.is_axis_aligned() {
        let x0 = m.a * r.x0 + m.e;
        let x1 = m.a * r.x1 + m.e;
        let y0 = m.d * r.y0 + m.f;
        let y1 = m.d * r.y1 + m.f;
        return Rect::new(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
    }
    let mut out = Rect::EMPTY;
    for (x, y) in [(r.x0, r.y0), (r.x1, r.y0), (r.x0, r.y1), (r.x1, r.y1)] {
        let p = m.apply(crate::raster::Pt::new(x, y));
        out.union_pt(p.x, p.y);
    }
    out
}

impl Scene {
    /// Rasterize a part of the scene. `scene_from_display` rotates the scene
    /// into display orientation; `display_rect` is the visible area in display
    /// units and `scale` the number of device pixels per display unit.
    ///
    /// This is the historical white-paper entry point: it renders with
    /// `RenderStyle::default()` (white paper, near-black ink). Use
    /// [`Scene::render_with_style`] to rasterize directly in a theme palette.
    #[allow(dead_code)]
    pub fn render(
        &self,
        scene_from_display: &Affine,
        display_rect: Rect,
        scale: f32,
        dw: usize,
        dh: usize,
    ) -> Canvas {
        self.render_with_style(
            scene_from_display,
            display_rect,
            scale,
            dw,
            dh,
            RenderStyle::default(),
        )
    }

    /// Rasterize a part of the scene in the given palette.
    ///
    /// The canvas starts as `style.paper`. Near-achromatic fills (black ink,
    /// white paper backgrounds, grey antialias/vector shades) are remapped
    /// through `style.map_ink`; genuinely coloured fills are left untouched.
    /// Embedded images are drawn as they are, over the themed paper, so
    /// photographs are never tinted or inverted. The scene/display transform
    /// math is identical to [`Scene::render`], including rotated pages.
    pub fn render_with_style(
        &self,
        scene_from_display: &Affine,
        display_rect: Rect,
        scale: f32,
        dw: usize,
        dh: usize,
        style: RenderStyle,
    ) -> Canvas {
        let mut canvas = Canvas::new(dw, dh, style.paper_rgba());
        if dw == 0 || dh == 0 || !(scale.is_finite()) || scale <= 0.0 {
            return canvas;
        }
        let d_from_disp = Affine::new(
            scale,
            0.0,
            0.0,
            scale,
            -display_rect.x0 * scale,
            -display_rect.y0 * scale,
        );
        // `scene_from_display` maps display space into scene space; invert it so
        // we can go scene -> device.
        let disp_from_scene = match scene_from_display.invert() {
            Some(m) => m,
            None => return canvas,
        };
        let d_from_scene = d_from_disp.mul(disp_from_scene);
        let full = Rect::from_xywh(0.0, 0.0, dw as f32, dh as f32);
        for draw in &self.draws {
            match draw {
                Draw::Fill {
                    path,
                    color,
                    alpha,
                    clip,
                    bounds,
                } => {
                    let b = map_rect(bounds, &d_from_scene);
                    if b.intersect(&full).is_empty() {
                        continue;
                    }
                    let cl = map_rect(clip, &d_from_scene).intersect(&full);
                    if cl.is_empty() {
                        continue;
                    }
                    // Paper, ink and grey shades take the theme palette;
                    // coloured artwork keeps its own colours. The alpha
                    // channel is passed through unchanged.
                    let mut fill = *color;
                    let mx = fill[0].max(fill[1]).max(fill[2]);
                    let mn = fill[0].min(fill[1]).min(fill[2]);
                    if mx - mn <= ACHROMATIC_TOLERANCE {
                        let mapped = style.map_ink([fill[0], fill[1], fill[2]]);
                        fill[0] = mapped[0];
                        fill[1] = mapped[1];
                        fill[2] = mapped[2];
                    }
                    // Cheap cull: very thin lines still paint, so expand a touch.
                    canvas.fill(path, &d_from_scene, fill, *alpha, cl.expand(1.0));
                }
                Draw::Image {
                    index,
                    unit,
                    alpha,
                    clip,
                    bounds,
                } => {
                    let b = map_rect(bounds, &d_from_scene);
                    if b.intersect(&full).is_empty() {
                        continue;
                    }
                    let cl = map_rect(clip, &d_from_scene).intersect(&full);
                    if cl.is_empty() {
                        continue;
                    }
                    let img = match self.images.get(*index as usize) {
                        Some(i) => i,
                        None => continue,
                    };
                    let m = d_from_scene.mul(*unit);
                    canvas.draw_image(&img.pix, &m, img.alpha * alpha, img.mask.as_deref(), cl);
                }
            }
        }
        canvas
    }
}

pub struct Pdf {
    pub doc: Arc<Doc>,
    scenes: std::sync::Mutex<crate::util::Cache<usize, Arc<Scene>>>,
    /// Normalized searchable text per page (bounded LRU). Kept apart from
    /// `scenes`: search never needs glyph outlines or decoded images.
    texts: std::sync::Mutex<crate::util::Cache<usize, Arc<PageText>>>,
}

/// One selectable/extractable word on a PDF page.
///
/// `line` is the index of the visual line in the page's extracted reading
/// order; words are returned line by line, left-to-right/top-to-bottom as
/// laid out. `rects` are ink/advance boxes in display page coordinates (the
/// same units as [`Pdf::page_size`]), split where one word is drawn from
/// several text runs so inferred spaces between runs are never covered.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfWord {
    #[allow(dead_code)]
    pub line: usize,
    pub text: String,
    pub rects: Vec<[f32; 4]>,
}

impl Pdf {
    pub fn open(path: &std::path::Path) -> Result<Pdf, String> {
        let doc = Arc::new(Doc::open(path)?);
        Ok(Pdf {
            doc,
            scenes: std::sync::Mutex::new(crate::util::Cache::new(6)),
            // 32 dense pages cost a few megabytes and make repeated queries
            // (search-as-you-type, next/previous) free on small and medium books.
            texts: std::sync::Mutex::new(crate::util::Cache::new(32)),
        })
    }

    pub fn title(&self) -> String {
        self.doc.title.clone()
    }

    pub fn page_count(&self) -> usize {
        self.doc.page_count()
    }

    pub fn page_size(&self, index: usize) -> Option<(f32, f32)> {
        let page = self.doc.page(index)?;
        Some(display_size(&page))
    }

    /// Display size and the transform from display space back into scene space.
    pub fn geometry(&self, index: usize) -> Option<((f32, f32), Affine)> {
        let page = self.doc.page(index)?;
        let (w, h) = display_size(&page);
        Some(((w, h), scene_from_display(&page)))
    }

    pub fn scene(&self, index: usize) -> Result<Arc<Scene>, String> {
        if let Ok(mut guard) = self.scenes.lock() {
            if let Some(s) = guard.get(&index) {
                return Ok(s.clone());
            }
            let page = match self.doc.page(index) {
                Some(p) => p,
                None => return Err("page index out of range".into()),
            };
            let scene = Arc::new(content::build_scene(&self.doc, &page)?);
            guard.insert(index, scene.clone());
            return Ok(scene);
        }
        Err("scene cache unavailable".into())
    }

    /// Plain text of one page in reading order, lines separated by `\n`, in
    /// display orientation. Empty when the page has no extractable text or the
    /// index is out of range. Unmapped character codes are skipped.
    #[allow(dead_code)]
    pub fn page_text(&self, index: usize) -> String {
        match self.page_search_text(index) {
            Some(t) => t
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            None => String::new(),
        }
    }

    /// Case-insensitive, non-overlapping in-document text search.
    ///
    /// `query` is matched against normalized page text (runs of whitespace,
    /// including the gaps inferred between separately positioned text chunks,
    /// count as one space). Hits are returned in page order and within a page
    /// in reading order. Every hit's rectangles are in display page units, the
    /// same coordinate space as [`Pdf::page_size`] and the viewer's page rect,
    /// and already account for `/Rotate`. A page whose content cannot be
    /// decoded or contains no text simply yields no hits.
    pub fn search(&self, query: &str) -> Vec<SearchHit> {
        let needle = fold_query(&normalize_query(query));
        if needle.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for page in 0..self.doc.page_count() {
            let text = match self.page_search_text(page) {
                Some(t) => t,
                None => continue,
            };
            text.find_hits(&needle, page, &mut hits);
        }
        hits
    }

    /// Words with page-space geometry for user text selection and persistent
    /// highlights. Empty for pages with no decodable/extractable text. This
    /// uses the same reading-order line assembly and character boxes as text
    /// search, so selecting highlighted words always yields the searched text.
    pub fn words(&self, index: usize) -> Vec<PdfWord> {
        let Some(page) = self.page_search_text(index) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (line_no, line) in page.lines.iter().enumerate() {
            let chars: Vec<char> = line.text.chars().collect();
            let mut i = 0usize;
            while i < chars.len() {
                if chars[i].is_whitespace() {
                    i += 1;
                    continue;
                }
                let start = i;
                while i < chars.len() && !chars[i].is_whitespace() {
                    i += 1;
                }
                let end = i;
                let mut rects = Vec::new();
                let mut owner = u32::MAX;
                let mut acc: Option<Rect> = None;
                let flush = |owner: u32, acc: &mut Option<Rect>, rects: &mut Vec<[f32; 4]>| {
                    if owner == u32::MAX {
                        return;
                    }
                    let r = acc.take().or_else(|| {
                        page.span_rects
                            .get(owner as usize)
                            .map(|b| Rect::new(b[0], b[1], b[2], b[3]))
                    });
                    if let Some(r) = r {
                        if !r.is_empty()
                            && r.x0.is_finite()
                            && r.y0.is_finite()
                            && r.x1.is_finite()
                            && r.y1.is_finite()
                        {
                            rects.push([r.x0, r.y0, r.x1, r.y1]);
                        }
                    }
                };
                for k in start..end {
                    let o = line.owners.get(k).copied().unwrap_or(u32::MAX);
                    if o != owner {
                        flush(owner, &mut acc, &mut rects);
                        owner = o;
                    }
                    if let Some(b) = line.rects.get(k).copied().flatten() {
                        let r = Rect::new(b[0], b[1], b[2], b[3]);
                        acc = Some(match acc {
                            Some(a) => Rect::new(
                                a.x0.min(r.x0),
                                a.y0.min(r.y0),
                                a.x1.max(r.x1),
                                a.y1.max(r.y1),
                            ),
                            None => r,
                        });
                    }
                }
                flush(owner, &mut acc, &mut rects);
                if !rects.is_empty() {
                    out.push(PdfWord {
                        line: line_no,
                        text: chars[start..end].iter().collect(),
                        rects,
                    });
                }
            }
        }
        out
    }

    fn page_search_text(&self, index: usize) -> Option<Arc<PageText>> {
        let mut guard = self.texts.lock().ok()?;
        if let Some(t) = guard.get(&index) {
            return Some(t.clone());
        }
        let page = self.doc.page(index)?;
        // A malformed or undecodable page contributes no text: searching must
        // never fail just because one page in the book is broken.
        let spans = content::extract_text(&self.doc, &page).unwrap_or_default();
        let text = Arc::new(PageText::build(&spans));
        guard.insert(index, text.clone());
        Some(text)
    }

    /// Table of contents built from the document catalog's `/Outlines` tree.
    ///
    /// `page` is the zero-based display page index resolved from each item's
    /// `/Dest` or `/GoTo` action: explicit `[page /XYZ ...]` destinations,
    /// named destinations from the catalog `/Dests` dictionary or `/Names`
    /// name tree, and relative outline nesting (`depth` 0 for top-level
    /// chapters) are supported. Pages are clamped to the document range.
    /// Items without a resolvable target are skipped, though their children
    /// are still visited. A missing, empty or malformed outline tree yields an
    /// empty list; cycles and broken references are tolerated.
    pub fn toc(&self) -> Vec<TocEntry> {
        let doc = &self.doc;
        let page_count = doc.page_count();
        if page_count == 0 {
            return Vec::new();
        }
        let catalog = match catalog_dict(doc) {
            Some(c) => c,
            None => return Vec::new(),
        };
        let outlines = match doc
            .rget(&catalog, "Outlines")
            .and_then(|o| o.as_dict().cloned())
        {
            Some(o) => o,
            None => return Vec::new(),
        };
        let pages = page_ref_map(doc, &catalog);
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        let mut budget = MAX_TOC_ITEMS;
        let first = outlines.get("First").cloned();
        walk_outline_items(
            doc,
            first,
            0,
            page_count,
            &catalog,
            &pages,
            &mut visited,
            &mut out,
            &mut budget,
        );
        out
    }
}

pub fn display_size(page: &Page) -> (f32, f32) {
    let w = page.media.width();
    let h = page.media.height();
    match page.rotate.rem_euclid(360) {
        90 | 270 => (h, w),
        _ => (w, h),
    }
}

/// Maps display space (rotated as shown) back to scene space (unrotated page).
pub fn scene_from_display(page: &Page) -> Affine {
    let w = page.media.width();
    let h = page.media.height();
    match page.rotate.rem_euclid(360) {
        90 => Affine::new(0.0, -1.0, 1.0, 0.0, 0.0, h),
        180 => Affine::new(-1.0, 0.0, 0.0, -1.0, w, h),
        270 => Affine::new(0.0, 1.0, -1.0, 0.0, w, 0.0),
        _ => Affine::IDENTITY,
    }
}

// -- In-document text search -------------------------------------------------
//
// Text capture happens in `content::extract_text` (text-only interpreter, no
// outlines, no images). The runs it returns are in display space; here they
// are grouped into visual lines, normalized into searchable text with a glyph
// box per character, and matched against the query. The assembled text is
// cached per page so repeated queries only pay for the matching itself.

/// Minimum cosine between two run directions for them to count as the same
/// orientation (about 5.7 degrees).
const DIRECTION_SAME: f32 = 0.995;
/// Baseline tolerance as a fraction of the largest font size on the line.
const BASELINE_TOLERANCE: f32 = 0.35;
/// Characters that carry no visible text and should not interrupt a word.
fn is_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{200B}'
            | '\u{200C}'
            | '\u{200D}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2060}'
            | '\u{FEFF}'
    )
}

fn fold_push(c: char, out: &mut Vec<char>) {
    if c.is_ascii() {
        out.push(c.to_ascii_lowercase());
    } else {
        out.extend(c.to_lowercase());
    }
}

/// Normalize the query: collapse whitespace runs to single spaces, trim, drop
/// invisible format characters.
fn normalize_query(query: &str) -> Vec<char> {
    let mut out: Vec<char> = Vec::with_capacity(query.len());
    for c in query.chars() {
        if c.is_whitespace() {
            if !out.is_empty() && *out.last().unwrap() != ' ' {
                out.push(' ');
            }
        } else if c.is_control() || is_ignorable(c) {
            continue;
        } else {
            out.push(c);
        }
    }
    while out.last() == Some(&' ') {
        out.pop();
    }
    out
}

fn fold_query(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    for &c in chars {
        fold_push(c, &mut out);
    }
    out
}

// -- Table of contents -------------------------------------------------------

const MAX_TOC_ITEMS: usize = 100_000;
const MAX_TOC_DEPTH: usize = 32;

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).rposition(|w| w == needle)
}

fn root_to_catalog(doc: &Doc, root: &Obj) -> Option<Dict> {
    let obj = match root {
        Obj::Ref(n) => doc.get_obj(*n),
        other => other.clone(),
    };
    let d = obj.as_dict()?;
    if d.name("Type") == Some("Catalog")
        || d.dget("Outlines").is_some()
        || d.dget("Pages").is_some()
    {
        Some(d.clone())
    } else {
        None
    }
}

/// Classic trailer dictionaries (the newest one carrying a valid `/Root`).
fn catalog_from_trailers(doc: &Doc) -> Option<Dict> {
    let data: &[u8] = doc.data.as_slice();
    let mut end = data.len();
    let mut tries = 0;
    while tries < 64 {
        tries += 1;
        let idx = rfind(&data[..end], b"trailer")?;
        if let Some((Obj::Dict(d), _)) = parse_obj(data, idx + 7, 0) {
            if let Some(root) = d.get("Root") {
                if let Some(cat) = root_to_catalog(doc, root) {
                    return Some(cat);
                }
            }
        }
        if idx == 0 {
            break;
        }
        end = idx;
    }
    None
}

/// `/Root n g R` entries: trailerless files (cross-reference streams) carry
/// the catalog reference in the xref stream dictionary instead.
fn catalog_from_root_refs(doc: &Doc) -> Option<Dict> {
    let data: &[u8] = doc.data.as_slice();
    let mut end = data.len();
    let mut tries = 0;
    while tries < 64 {
        tries += 1;
        let idx = rfind(&data[..end], b"/Root")?;
        if let Some(cat) = parse_root_ref_at(doc, idx + 5) {
            return Some(cat);
        }
        if idx == 0 {
            break;
        }
        end = idx;
    }
    None
}

fn parse_root_ref_at(doc: &Doc, mut pos: usize) -> Option<Dict> {
    let data: &[u8] = doc.data.as_slice();
    let skip = |p: &mut usize| {
        let mut lx = Lexer::new(data, *p);
        lx.skip_ws();
        *p = lx.pos;
    };
    skip(&mut pos);
    let (num, np) = parse_obj(data, pos, 0)?;
    let num = match num {
        Obj::Int(i) if i >= 0 => i as u32,
        _ => return None,
    };
    pos = np;
    skip(&mut pos);
    let (gen, np) = parse_obj(data, pos, 0)?;
    if !matches!(gen, Obj::Int(_)) {
        return None;
    }
    pos = np;
    skip(&mut pos);
    if data.get(pos) != Some(&b'R') {
        return None;
    }
    if let Some(&after) = data.get(pos + 1) {
        if after.is_ascii_alphanumeric() {
            return None;
        }
    }
    root_to_catalog(doc, &Obj::Ref(num))
}

/// Last resort for files repaired by reconstruction: locate a raw
/// `/Type /Catalog` object and resolve its object number through the doc.
fn catalog_from_raw_type(doc: &Doc) -> Option<Dict> {
    let data: &[u8] = doc.data.as_slice();
    let mut end = data.len();
    let mut tries = 0;
    while tries < 32 {
        tries += 1;
        let idx = rfind(&data[..end], b"/Catalog")?;
        let lo = idx.saturating_sub(8192);
        if let Some(rel) = rfind(&data[lo..idx], b"obj") {
            let obj_pos = lo + rel;
            let prefix = String::from_utf8_lossy(&data[lo..obj_pos]);
            let mut words = prefix.split_whitespace().rev();
            let _gen = words.next();
            if let Some(num) = words.next().and_then(|s| s.parse::<u32>().ok()) {
                if let Some(d) = doc.get_obj(num).as_dict() {
                    if d.name("Type") == Some("Catalog") {
                        return Some(d.clone());
                    }
                }
            }
        }
        if idx == 0 {
            break;
        }
        end = idx;
    }
    None
}

/// The document catalog dictionary, found through the trailer `/Root` using
/// only the public `Doc` API (raw bytes plus `get_obj`).
fn catalog_dict(doc: &Doc) -> Option<Dict> {
    catalog_from_trailers(doc)
        .or_else(|| catalog_from_root_refs(doc))
        .or_else(|| catalog_from_raw_type(doc))
}

/// Map page object numbers to zero-based page indices by walking the catalog
/// page tree in the same order the document's page list was built.
fn page_ref_map(doc: &Doc, catalog: &Dict) -> HashMap<u32, usize> {
    let mut map = HashMap::new();
    let mut visited = HashSet::new();
    let mut next = 0usize;
    let mut guard = 0usize;
    if let Some(root) = catalog.get("Pages") {
        walk_page_refs(doc, root, &mut map, &mut visited, &mut next, &mut guard, 0);
    }
    map
}

fn walk_page_refs(
    doc: &Doc,
    raw: &Obj,
    map: &mut HashMap<u32, usize>,
    visited: &mut HashSet<u32>,
    next: &mut usize,
    guard: &mut usize,
    depth: usize,
) {
    if *guard > 200_000 || depth > 64 {
        return;
    }
    *guard += 1;
    let (num, resolved) = match raw {
        Obj::Ref(n) => {
            if !visited.insert(*n) {
                return;
            }
            (Some(*n), doc.get_obj(*n))
        }
        other => (None, other.clone()),
    };
    let dict = match resolved.as_dict() {
        Some(d) => d,
        None => return,
    };
    if let Some(kids) = doc
        .rget(dict, "Kids")
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
    {
        for kid in &kids {
            walk_page_refs(doc, kid, map, visited, next, guard, depth + 1);
        }
    } else if dict.dget("Contents").is_some() || dict.name("Type") == Some("Page") {
        if let Some(n) = num {
            map.entry(n).or_insert(*next);
        }
        *next += 1;
    }
}

fn walk_outline_items(
    doc: &Doc,
    first: Option<Obj>,
    depth: usize,
    page_count: usize,
    catalog: &Dict,
    pages: &HashMap<u32, usize>,
    visited: &mut HashSet<u32>,
    out: &mut Vec<TocEntry>,
    budget: &mut usize,
) {
    if depth > MAX_TOC_DEPTH {
        return;
    }
    let mut next = first;
    let mut siblings = 0usize;
    while let Some(raw) = next.take() {
        if *budget == 0 || siblings >= MAX_TOC_ITEMS {
            break;
        }
        siblings += 1;
        let dict = match &raw {
            Obj::Ref(n) => {
                // Each outline item object is visited at most once: a /Next or
                // /First that points back into the tree ends the walk.
                if !visited.insert(*n) {
                    break;
                }
                match doc.get_obj(*n).as_dict().cloned() {
                    Some(d) => d,
                    None => break,
                }
            }
            Obj::Dict(d) => d.clone(),
            _ => break,
        };
        *budget = budget.saturating_sub(1);
        let title = dict
            .get("Title")
            .and_then(|t| doc.resolve(t).as_bytes().map(decode_pdf_text))
            .map(|t| sanitize_title(&t))
            .unwrap_or_default();
        if !title.is_empty() {
            if let Some(page) = outline_target_page(doc, &dict, catalog, pages) {
                out.push(TocEntry::new(title, page.min(page_count - 1), depth));
            }
        }
        if *budget == 0 {
            break;
        }
        if let Some(child) = dict.get("First").cloned() {
            walk_outline_items(
                doc,
                Some(child),
                depth + 1,
                page_count,
                catalog,
                pages,
                visited,
                out,
                budget,
            );
        }
        next = dict.get("Next").cloned();
    }
}

fn sanitize_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for c in raw.chars() {
        if c.is_whitespace() || c.is_control() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else if c == '\u{FFFD}' || c == '\u{FEFF}' {
            continue;
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(c);
        }
    }
    out
}

/// Decode a PDF text string: UTF-16BE or UTF-8 with a byte-order mark,
/// otherwise PDFDocEncoding (ASCII and Latin-1 with its special 0x80..0xA0
/// range, which is close enough to WinAnsi for real-world titles).
fn decode_pdf_text(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]));
        return char::decode_utf16(units)
            .map(|r| r.unwrap_or('\u{FFFD}'))
            .collect();
    }
    if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b < 0x80 {
            out.push(b as char);
        } else if let Some(c) = pdf_doc_encoding(b) {
            out.push(c);
        } else {
            out.push('\u{FFFD}');
        }
    }
    out
}

fn pdf_doc_encoding(b: u8) -> Option<char> {
    Some(match b {
        0x80 => '\u{2022}',
        0x81 => '\u{2020}',
        0x82 => '\u{2021}',
        0x83 => '\u{2026}',
        0x84 => '\u{2014}',
        0x85 => '\u{2013}',
        0x86 => '\u{0192}',
        0x87 => '\u{2044}',
        0x88 => '\u{2039}',
        0x89 => '\u{203A}',
        0x8A => '\u{2212}',
        0x8B => '\u{2030}',
        0x8C => '\u{201E}',
        0x8D => '\u{201C}',
        0x8E => '\u{201D}',
        0x8F => '\u{2018}',
        0x90 => '\u{2019}',
        0x91 => '\u{201A}',
        0x92 => '\u{2122}',
        0x93 => '\u{FB01}',
        0x94 => '\u{FB02}',
        0x95 => '\u{0141}',
        0x96 => '\u{0152}',
        0x97 => '\u{0160}',
        0x98 => '\u{0178}',
        0x99 => '\u{017D}',
        0x9A => '\u{0131}',
        0x9B => '\u{0142}',
        0x9C => '\u{0153}',
        0x9D => '\u{0161}',
        0x9E => '\u{017E}',
        0xA0 => '\u{20AC}',
        0x9F | 0xAD => return None,
        _ => char::from_u32(b as u32)?,
    })
}

fn outline_target_page(
    doc: &Doc,
    item: &Dict,
    catalog: &Dict,
    pages: &HashMap<u32, usize>,
) -> Option<usize> {
    if let Some(dest) = item.get("Dest") {
        let mut seen = HashSet::new();
        if let Some(p) = dest_page(doc, dest, catalog, pages, &mut seen, 0) {
            return Some(p);
        }
    }
    let action = item.get("A").map(|o| doc.resolve(o))?;
    let action = action.as_dict()?;
    let is_goto = match action.get("S").map(|o| doc.resolve(o)) {
        Some(Obj::Name(n)) => n == "GoTo",
        _ => false,
    };
    if !is_goto {
        return None;
    }
    let dest = action.get("D")?;
    let mut seen = HashSet::new();
    dest_page(doc, dest, catalog, pages, &mut seen, 0)
}

fn named_dest_page(
    doc: &Doc,
    key: Vec<u8>,
    catalog: &Dict,
    pages: &HashMap<u32, usize>,
    seen: &mut HashSet<Vec<u8>>,
    depth: usize,
) -> Option<usize> {
    if depth > 16 || !seen.insert(key.clone()) {
        return None;
    }
    let value = lookup_named_destination(doc, &key, catalog)?;
    dest_page(doc, &value, catalog, pages, seen, depth + 1)
}

fn dest_page(
    doc: &Doc,
    raw: &Obj,
    catalog: &Dict,
    pages: &HashMap<u32, usize>,
    seen: &mut HashSet<Vec<u8>>,
    depth: usize,
) -> Option<usize> {
    if depth > 16 {
        return None;
    }
    let obj = match raw {
        Obj::Ref(_) => doc.resolve(raw),
        other => other.clone(),
    };
    match obj {
        Obj::Array(items) => {
            let first = items.first()?;
            match first {
                // Explicit destination: [pageRef /XYZ left top zoom] etc. The
                // rest of the array only positions the view within the page.
                Obj::Ref(n) => {
                    if let Some(&idx) = pages.get(n) {
                        return Some(idx);
                    }
                    // Not a known page leaf: it may be an indirect destination.
                    match doc.get_obj(*n) {
                        Obj::Array(_) | Obj::Dict(_) | Obj::Name(_) | Obj::Str(_) => {
                            dest_page(doc, first, catalog, pages, seen, depth + 1)
                        }
                        _ => None,
                    }
                }
                // Page number as an integer (remote-style or producer quirk);
                // zero-based in practice for local destinations that use it.
                Obj::Int(i) => Some((*i).max(0) as usize),
                other => dest_page(doc, other, catalog, pages, seen, depth + 1),
            }
        }
        Obj::Dict(d) => {
            let target = d.get("D")?;
            dest_page(doc, target, catalog, pages, seen, depth + 1)
        }
        Obj::Name(n) => named_dest_page(doc, n.into_bytes(), catalog, pages, seen, depth),
        Obj::Str(s) => named_dest_page(doc, s, catalog, pages, seen, depth),
        _ => None,
    }
}

fn lookup_named_destination(doc: &Doc, key: &[u8], catalog: &Dict) -> Option<Obj> {
    // 1) Catalog /Dests dictionary: keys are PDF names.
    if let Some(dests) = doc
        .rget(catalog, "Dests")
        .and_then(|o| o.as_dict().cloned())
    {
        let key_str = String::from_utf8_lossy(key);
        if let Some(v) = dests.get(key_str.as_ref()) {
            return Some(v.clone());
        }
        if let Some((_, v)) = dests.iter().find(|(k, _)| k.as_bytes() == key) {
            return Some(v.clone());
        }
    }
    // 2) Catalog /Names /Dests name tree: keys are PDF strings.
    let names = doc
        .rget(catalog, "Names")
        .and_then(|o| o.as_dict().cloned())?;
    let tree = names.get("Dests")?.clone();
    let mut visited = HashSet::new();
    find_in_name_tree(doc, &tree, key, 0, &mut visited)
}

fn find_in_name_tree(
    doc: &Doc,
    raw: &Obj,
    needle: &[u8],
    depth: usize,
    visited: &mut HashSet<u32>,
) -> Option<Obj> {
    if depth > 32 {
        return None;
    }
    let resolved = match raw {
        Obj::Ref(n) => {
            if !visited.insert(*n) {
                return None;
            }
            doc.get_obj(*n)
        }
        other => other.clone(),
    };
    let dict = resolved.as_dict()?;
    if let Some(pairs) = doc
        .rget(dict, "Names")
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
    {
        for pair in pairs.as_chunks::<2>().0 {
            let hit = match &pair[0] {
                Obj::Str(s) => s.as_slice() == needle,
                Obj::Name(n) => n.as_bytes() == needle,
                _ => false,
            };
            if hit {
                return Some(pair[1].clone());
            }
        }
    }
    if let Some(kids) = doc
        .rget(dict, "Kids")
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
    {
        for kid in &kids {
            if let Some(v) = find_in_name_tree(doc, kid, needle, depth + 1, visited) {
                return Some(v);
            }
        }
    }
    None
}

/// One character of a normalized line, with the geometry that produced it.
struct LineChar {
    ch: char,
    /// Glyph advance box in display page units; `None` for spaces and gaps.
    rect: Option<[f32; 4]>,
    /// Index of the text run that produced the character (for fallback
    /// geometry), or `u32::MAX` for a gap inferred between two runs.
    owner: u32,
}

/// A visual line of normalized searchable text plus per-character geometry.
struct TextLine {
    text: String,
    /// Parallel to the characters of `text`: glyph box, if there is one.
    rects: Vec<Option<[f32; 4]>>,
    /// Parallel to the characters of `text`: owning run index.
    owners: Vec<u32>,
    /// `text` lowercased per character (`to_lowercase` may expand a char).
    folded: Vec<char>,
    /// For each folded character, its index among the characters of `text`.
    fold_map: Vec<u32>,
    /// Byte offset of every character of `text`, plus `text.len()`.
    bytes: Vec<usize>,
}

/// Searchable representation of one page.
struct PageText {
    lines: Vec<TextLine>,
    /// Whole-run boxes, used as fallback geometry for degenerate glyph boxes.
    span_rects: Vec<[f32; 4]>,
}

impl PageText {
    fn build(spans: &[content::TextSpan]) -> PageText {
        let span_rects = spans.iter().map(|s| s.rect).collect();
        PageText {
            lines: assemble_lines(spans),
            span_rects,
        }
    }

    /// Find all non-overlapping occurrences of the folded needle.
    fn find_hits(&self, needle: &[char], page: usize, out: &mut Vec<SearchHit>) {
        let m = needle.len();
        if m == 0 {
            return;
        }
        for line in &self.lines {
            let folded = &line.folded;
            if folded.len() < m {
                continue;
            }
            let mut i = 0usize;
            while i + m <= folded.len() {
                if &folded[i..i + m] == needle {
                    if let Some(hit) = self.make_hit(line, i, m, page) {
                        out.push(hit);
                    }
                    i += m;
                } else {
                    i += 1;
                }
            }
        }
    }

    fn make_hit(
        &self,
        line: &TextLine,
        folded_start: usize,
        folded_len: usize,
        page: usize,
    ) -> Option<SearchHit> {
        // Map the match back from folded characters to characters of `text`.
        let orig_start = *line.fold_map.get(folded_start)? as usize;
        let orig_last = *line.fold_map.get(folded_start + folded_len - 1)? as usize;
        let orig_end = (orig_last + 1).min(line.rects.len());
        if orig_start >= orig_end {
            return None;
        }
        // Union the glyph boxes run by run. A query spanning separately drawn
        // chunks yields one rectangle per chunk; an inferred gap between runs
        // separates rectangles.
        let mut rects: Vec<[f32; 4]> = Vec::new();
        let mut owner = u32::MAX;
        let mut acc: Option<Rect> = None;
        let flush = |owner: u32, acc: &mut Option<Rect>, rects: &mut Vec<[f32; 4]>| {
            if owner != u32::MAX {
                let fallback = self
                    .span_rects
                    .get(owner as usize)
                    .map(|r| Rect::new(r[0], r[1], r[2], r[3]));
                if let Some(r) = acc.take().or(fallback) {
                    if !r.is_empty()
                        && r.x0.is_finite()
                        && r.y0.is_finite()
                        && r.x1.is_finite()
                        && r.y1.is_finite()
                    {
                        rects.push([r.x0, r.y0, r.x1, r.y1]);
                    }
                }
            }
            *acc = None;
        };
        for k in orig_start..orig_end {
            let o = line.owners[k];
            if o != owner {
                flush(owner, &mut acc, &mut rects);
                owner = o;
            }
            if o == u32::MAX {
                continue;
            }
            if let Some(b) = line.rects[k] {
                let r = Rect::new(b[0], b[1], b[2], b[3]);
                acc = Some(match acc {
                    Some(a) => Rect::new(
                        a.x0.min(r.x0),
                        a.y0.min(r.y0),
                        a.x1.max(r.x1),
                        a.y1.max(r.y1),
                    ),
                    None => r,
                });
            }
        }
        flush(owner, &mut acc, &mut rects);
        if rects.is_empty() {
            return None;
        }
        let byte_start = *line.bytes.get(orig_start)?;
        let byte_end = *line.bytes.get(orig_end)?;
        let preview = crate::search::preview_around(
            &line.text,
            byte_start,
            byte_end.saturating_sub(byte_start),
            90,
        );
        if preview.is_empty() {
            return None;
        }
        Some(SearchHit {
            page,
            rects,
            preview,
        })
    }
}

/// Group captured runs into reading-ordered visual lines.
fn assemble_lines(spans: &[content::TextSpan]) -> Vec<TextLine> {
    // Cluster runs by reading direction. Almost every page has a single
    // cluster; separate ones only appear for rotated annotations, watermarks
    // or labels set at another angle. On a `/Rotate 90` page all runs share
    // the display direction (0, 1), so the phrase stays one line.
    let mut clusters: Vec<([f32; 2], Vec<usize>, usize)> = Vec::new();
    for (i, s) in spans.iter().enumerate() {
        if s.text.is_empty() || s.chars.len() != s.text.chars().count() {
            continue;
        }
        let (dx, dy) = (s.dir[0], s.dir[1]);
        let len = (dx * dx + dy * dy).sqrt();
        if !len.is_finite() || len < 0.5 {
            continue;
        }
        let dir = [dx / len, dy / len];
        let weight = s.text.chars().count();
        let mut placed = false;
        for c in clusters.iter_mut() {
            let dot = c.0[0] * dir[0] + c.0[1] * dir[1];
            if dot >= DIRECTION_SAME {
                c.1.push(i);
                c.2 += weight;
                placed = true;
                break;
            }
        }
        if !placed {
            clusters.push((dir, vec![i], weight));
        }
    }
    // Dominant text direction first (normally the reading order of the page).
    clusters.sort_by(|a, b| b.2.cmp(&a.2));
    let mut lines_out: Vec<TextLine> = Vec::new();
    for (d, members, _weight) in clusters {
        let n = [-d[1], d[0]];
        let across = |p: [f32; 2]| -> f32 { n[0] * p[0] + n[1] * p[1] };
        let along = |p: [f32; 2]| -> f32 { d[0] * p[0] + d[1] * p[1] };
        let mut items: Vec<(usize, f32, f32)> = members
            .iter()
            .map(|&i| {
                (
                    i,
                    across(spans[i].baseline_start),
                    along(spans[i].baseline_start),
                )
            })
            .collect();
        items.sort_by(|a, b| {
            a.1.partial_cmp(&b.1)
                .unwrap_or(Ordering::Equal)
                .then(a.2.partial_cmp(&b.2).unwrap_or(Ordering::Equal))
        });
        // Sorted by baseline offset, runs of one line are contiguous. For a
        // horizontal line (direction (1,0)) the offset is the display y, so
        // ascending offset is top-to-bottom reading order; for a page rotated
        // 90 degrees clockwise the offset is -x, so right-to-left columns come
        // out in their original top-to-bottom order.
        let mut groups: Vec<(f32, f32, Vec<usize>)> = Vec::new();
        for (i, off, _along) in items {
            let size = spans[i].size;
            let size = if size.is_finite() && size > 0.01 {
                size
            } else {
                10.0
            };
            let mut joined = false;
            if let Some(last) = groups.last_mut() {
                let tol = (BASELINE_TOLERANCE * last.1.max(size)).max(0.35);
                if (off - last.0).abs() <= tol {
                    last.2.push(i);
                    joined = true;
                }
            }
            if !joined {
                groups.push((off, size, vec![i]));
            }
        }
        for (_off, _size, mut idx) in groups {
            idx.sort_by(|&a, &b| {
                let pa = along(spans[a].baseline_start);
                let pb = along(spans[b].baseline_start);
                pa.partial_cmp(&pb).unwrap_or(Ordering::Equal)
            });
            if let Some(line) = build_line(spans, &idx, d) {
                lines_out.push(line);
            }
        }
    }
    lines_out
}

/// Join the runs of one visual line (already ordered along the reading
/// direction) into normalized text, inserting a single space wherever the
/// runs are visibly separated.
fn build_line(spans: &[content::TextSpan], idx: &[usize], d: [f32; 2]) -> Option<TextLine> {
    let along = |p: [f32; 2]| -> f32 { d[0] * p[0] + d[1] * p[1] };
    let mut chars: Vec<LineChar> = Vec::new();
    let mut prev: Option<(&content::TextSpan, f32)> = None;
    for &si in idx {
        let s = &spans[si];
        let start_along = along(s.baseline_start);
        let end_along = along(s.baseline_end);
        if let Some((p, p_end)) = prev {
            let em = if p.size.is_finite() && s.size.is_finite() {
                p.size.max(s.size).max(1.0)
            } else {
                10.0
            };
            let gap = start_along - p_end;
            let p_ws = p.text.chars().last().map_or(false, |c| c.is_whitespace());
            let n_ws = s.text.chars().next().map_or(false, |c| c.is_whitespace());
            if !p_ws && !n_ws {
                // A word gap is roughly 0.25-0.33 em; kerning inside a word is
                // far smaller. Separately positioned runs are split a little
                // more eagerly than chunks of one TJ array, where small TJ
                // adjustments are ordinary kerning.
                let visible = if s.op != p.op {
                    gap > 0.06 * em
                } else {
                    gap > 0.20 * em
                };
                if visible && chars.last().map_or(false, |c| c.ch != ' ') {
                    chars.push(LineChar {
                        ch: ' ',
                        rect: None,
                        owner: u32::MAX,
                    });
                }
            }
        }
        for (ch, tc) in s.text.chars().zip(s.chars.iter()) {
            if ch.is_whitespace() {
                if !chars.is_empty() && chars.last().map_or(true, |c| c.ch != ' ') {
                    chars.push(LineChar {
                        ch: ' ',
                        rect: None,
                        owner: si as u32,
                    });
                }
                continue;
            }
            if ch.is_control() || is_ignorable(ch) {
                continue;
            }
            let r = Rect::new(tc.rect[0], tc.rect[1], tc.rect[2], tc.rect[3]);
            let degenerate = r.is_empty()
                || !(r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite());
            chars.push(LineChar {
                ch,
                rect: if degenerate { None } else { Some(tc.rect) },
                owner: si as u32,
            });
        }
        prev = Some((s, end_along));
    }
    while chars.last().map_or(false, |c| c.ch == ' ') {
        chars.pop();
    }
    if chars.is_empty() {
        return None;
    }
    let mut text = String::with_capacity(chars.len() * 2);
    let mut rects = Vec::with_capacity(chars.len());
    let mut owners = Vec::with_capacity(chars.len());
    let mut folded = Vec::with_capacity(chars.len());
    let mut fold_map = Vec::with_capacity(chars.len());
    let mut bytes = Vec::with_capacity(chars.len() + 1);
    let mut byte = 0usize;
    for (i, lc) in chars.iter().enumerate() {
        bytes.push(byte);
        text.push(lc.ch);
        byte += lc.ch.len_utf8();
        rects.push(lc.rect);
        owners.push(lc.owner);
        if lc.ch.is_ascii() {
            folded.push(lc.ch.to_ascii_lowercase());
            fold_map.push(i as u32);
        } else {
            for low in lc.ch.to_lowercase() {
                folded.push(low);
                fold_map.push(i as u32);
            }
        }
    }
    bytes.push(byte);
    Some(TextLine {
        text,
        rects,
        owners,
        folded,
        fold_map,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::{FillRule, Path, Pixmap};
    use crate::theme::{RenderStyle, ThemeColors, ThemePreset};
    use crate::toc::TocEntry;

    // -- helpers ------------------------------------------------------------

    /// Optional extra coverage for a real-world PDF supplied by the person
    /// running the tests: `KETAB_TEST_PDF=/path/to/file.pdf cargo test`.
    /// Nothing is bundled with the repository; tests skip when it is unset.
    fn sample_pdf() -> Option<Pdf> {
        let path = std::env::var_os("KETAB_TEST_PDF")?;
        let path = std::path::Path::new(&path);
        if !path.is_file() {
            return None;
        }
        Pdf::open(path).ok()
    }

    fn pdf_from_bytes(bytes: Vec<u8>) -> Pdf {
        let doc = Doc::from_bytes(bytes, "synthetic".into()).expect("synthetic PDF parses");
        Pdf {
            doc: Arc::new(doc),
            scenes: std::sync::Mutex::new(crate::util::Cache::new(2)),
            texts: std::sync::Mutex::new(crate::util::Cache::new(4)),
        }
    }

    fn stream_obj(data: &[u8]) -> Vec<u8> {
        let mut s = format!("<< /Length {} >>\nstream\n", data.len()).into_bytes();
        s.extend_from_slice(data);
        s.extend_from_slice(b"\nendstream");
        s
    }

    /// Serialize numbered objects (index 0 = object 1) as a classic PDF file.
    fn assemble_pdf(objects: Vec<Vec<u8>>, root: u32) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets = Vec::new();
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(obj);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root {root} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    /// Objects given as (object number, body); gaps become `null`.
    fn objects_from(pairs: Vec<(u32, Vec<u8>)>) -> Vec<Vec<u8>> {
        let max = pairs.iter().map(|(n, _)| *n).max().unwrap_or(0);
        let mut objs: Vec<Vec<u8>> = (1..=max).map(|_| b"null".to_vec()).collect();
        for (n, body) in pairs {
            objs[(n - 1) as usize] = body;
        }
        objs
    }

    /// A minimal PDF with one Helvetica page per content stream.
    fn build_pdf(pages: &[&[u8]]) -> Vec<u8> {
        build_pdf_rotated(&pages.iter().map(|p| (*p, 0)).collect::<Vec<_>>())
    }

    /// Minimal PDF with one Helvetica page per `(content, /Rotate)` pair.
    fn build_pdf_rotated(pages: &[(&[u8], i32)]) -> Vec<u8> {
        let n = pages.len() as u32;
        let first_page = 4u32;
        let mut kids = String::new();
        for i in 0..n {
            kids.push_str(&format!("{} 0 R ", first_page + 2 * i));
        }
        let mut pairs: Vec<(u32, Vec<u8>)> = Vec::new();
        pairs.push((1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()));
        pairs.push((
            2,
            format!("<< /Type /Pages /Kids [ {kids}] /Count {n} >>").into_bytes(),
        ));
        pairs.push((
            3,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        ));
        for (i, (content, rotate)) in pages.iter().enumerate() {
            let page = first_page + 2 * i as u32;
            pairs.push((
                page,
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate {rotate} /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>", page + 1).into_bytes(),
            ));
            pairs.push((page + 1, stream_obj(content)));
        }
        assemble_pdf(objects_from(pairs), 1)
    }

    // -- themed rendering ---------------------------------------------------

    const CW: usize = 72;
    const CH: usize = 24;

    fn pix(canvas: &Canvas, x: usize, y: usize) -> [u8; 4] {
        let p = canvas.px[y * canvas.w + x];
        [
            (p & 0xFF) as u8,
            ((p >> 8) & 0xFF) as u8,
            ((p >> 16) & 0xFF) as u8,
            ((p >> 24) & 0xFF) as u8,
        ]
    }

    fn fill_region(scene: &mut Scene, x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba, alpha: f32) {
        let mut path = Path::new(FillRule::NonZero);
        path.move_to(x0, y0);
        path.line_to(x1, y0);
        path.line_to(x1, y1);
        path.line_to(x0, y1);
        path.close();
        let bounds = path.bounds();
        scene.draws.push(Draw::Fill {
            path: Arc::new(path),
            color,
            alpha,
            clip: Rect::from_xywh(0.0, 0.0, CW as f32, CH as f32),
            bounds,
        });
    }

    fn image_region(scene: &mut Scene, x: f32, y: f32, size: f32, rgb: [u8; 3]) {
        let pixmap = Pixmap {
            w: 2,
            h: 2,
            px: vec![crate::raster::pack_premul(rgb[0], rgb[1], rgb[2], 255); 4],
        };
        let index = scene.images.len() as u32;
        scene.images.push(Arc::new(SceneImage {
            pix: Arc::new(pixmap),
            alpha: 1.0,
            mask: None,
        }));
        let unit = Affine::translate(x, y).mul(Affine::scale(size, size));
        let bounds = map_rect(&Rect::new(0.0, 0.0, 1.0, 1.0), &unit);
        scene.draws.push(Draw::Image {
            index,
            unit,
            alpha: 1.0,
            clip: Rect::from_xywh(0.0, 0.0, CW as f32, CH as f32),
            bounds,
        });
    }

    fn sample_scene() -> Scene {
        let mut scene = Scene {
            draws: Vec::new(),
            images: Vec::new(),
        };
        // Pure black ink, mid grey (antialias/vector shade), white paper fill,
        // genuinely chromatic red and a near-neutral but chromatic warm tint.
        fill_region(&mut scene, 2.0, 2.0, 10.0, 10.0, [0, 0, 0, 255], 1.0);
        fill_region(&mut scene, 12.0, 2.0, 20.0, 10.0, [128, 128, 128, 255], 1.0);
        fill_region(&mut scene, 22.0, 2.0, 30.0, 10.0, [255, 255, 255, 255], 1.0);
        fill_region(&mut scene, 32.0, 2.0, 40.0, 10.0, [220, 30, 40, 255], 1.0);
        fill_region(&mut scene, 42.0, 2.0, 50.0, 10.0, [240, 230, 223, 255], 1.0);
        // Coloured "photo" and a neutral grey photo: neither may be tinted.
        image_region(&mut scene, 2.0, 12.0, 10.0, [20, 180, 220]);
        image_region(&mut scene, 14.0, 12.0, 10.0, [128, 128, 128]);
        // Half-transparent black fill.
        fill_region(&mut scene, 26.0, 12.0, 36.0, 22.0, [0, 0, 0, 255], 0.5);
        // Fully transparent fill: must not paint anything.
        fill_region(&mut scene, 38.0, 12.0, 48.0, 22.0, [255, 0, 0, 0], 1.0);
        scene
    }

    #[test]
    fn render_with_style_maps_paper_ink_and_keeps_images() {
        let scene = sample_scene();
        let full = Rect::from_xywh(0.0, 0.0, CW as f32, CH as f32);
        let plain = scene.render(&Affine::IDENTITY, full, 1.0, CW, CH);
        let default_styled =
            scene.render_with_style(&Affine::IDENTITY, full, 1.0, CW, CH, RenderStyle::default());
        assert_eq!(
            plain.px, default_styled.px,
            "render() must be render_with_style(RenderStyle::default())"
        );

        let sepia = RenderStyle::new([246, 235, 211], [66, 47, 28]);
        let themed = scene.render_with_style(&Affine::IDENTITY, full, 1.0, CW, CH, sepia);
        assert_eq!((themed.w, themed.h), (CW, CH));

        // Default (white paper): paper is pure white, black ink maps to the
        // default near-black ink, white fills stay white.
        assert_eq!(pix(&plain, 1, 1), [255, 255, 255, 255]);
        assert_eq!(pix(&plain, 5, 5), [24, 22, 20, 255]);
        assert_eq!(pix(&plain, 25, 5), [255, 255, 255, 255]);
        let grey_default = pix(&plain, 15, 5);
        assert_eq!(
            [grey_default[0], grey_default[1], grey_default[2]],
            RenderStyle::default().map_ink([128, 128, 128])
        );

        // Themed: canvas starts as style.paper; black ink -> style.ink; white
        // fills -> style.paper; greys blend between ink and paper.
        assert_eq!(pix(&themed, 1, 1), [246, 235, 211, 255]);
        assert_eq!(pix(&themed, 5, 5), [66, 47, 28, 255]);
        assert_eq!(pix(&themed, 25, 5), [246, 235, 211, 255]);
        let grey = pix(&themed, 15, 5);
        assert_eq!([grey[0], grey[1], grey[2]], sepia.map_ink([128, 128, 128]));
        assert_eq!(grey[3], 255);
        assert!(grey[0] > 66 && grey[0] < 246, "{grey:?}");

        // Genuinely coloured fills keep their colours in both modes.
        assert_eq!(pix(&plain, 35, 5), [220, 30, 40, 255]);
        assert_eq!(pix(&themed, 35, 5), [220, 30, 40, 255]);
        assert_eq!(pix(&themed, 45, 5), [240, 230, 223, 255]);

        // Images are untouched, coloured or grey, in both modes.
        for (x, expect) in [(6usize, [20u8, 180, 220, 255]), (18, [128, 128, 128, 255])] {
            assert_eq!(pix(&plain, x, 16), expect);
            assert_eq!(
                pix(&themed, x, 16),
                expect,
                "image pixels must not be tinted by the theme"
            );
        }

        // Alpha handling is identical: a half-transparent fill composites the
        // mapped colour with the same coverage over the themed paper.
        assert_eq!(pix(&plain, 30, 16), [139, 138, 137, 255]);
        assert_eq!(pix(&themed, 30, 16), [156, 141, 119, 255]);
        // A colour with zero alpha paints nothing in either mode.
        assert_eq!(pix(&plain, 42, 16), [255, 255, 255, 255]);
        assert_eq!(pix(&themed, 42, 16), [246, 235, 211, 255]);
    }

    #[test]
    fn text_contrast_strengthens_neutral_ink_but_never_tints_coloured_art_or_images() {
        let scene = sample_scene();
        let full = Rect::from_xywh(0.0, 0.0, CW as f32, CH as f32);
        let sepia = ThemeColors::preset(ThemePreset::LightSepia);
        let base_style = sepia.render_style();
        let strong_style = sepia.render_style_with_contrast(100);
        let base = scene.render_with_style(&Affine::IDENTITY, full, 1.0, CW, CH, base_style);
        let strong = scene.render_with_style(&Affine::IDENTITY, full, 1.0, CW, CH, strong_style);
        // Solid ink and neutral antialias/vector grey both gain separation;
        // paper and the alpha-compositing rule stay identical.
        assert_eq!(pix(&base, 5, 5), [66, 47, 28, 255]);
        assert_eq!(pix(&strong, 5, 5), [0, 0, 0, 255]);
        let grey_base = pix(&base, 15, 5);
        let grey_strong = pix(&strong, 15, 5);
        assert!(
            grey_strong[0] < grey_base[0]
                && grey_strong[1] < grey_base[1]
                && grey_strong[2] < grey_base[2],
            "neutral grey should move strongly toward dark ink: {grey_base:?} -> {grey_strong:?}"
        );
        assert_eq!(
            pix(&strong, 1, 1),
            [246, 235, 211, 255],
            "paper colour is preserved"
        );
        assert_eq!(
            pix(&strong, 25, 5),
            [246, 235, 211, 255],
            "white fills remain paper"
        );
        let half_base = pix(&base, 30, 16);
        let half_strong = pix(&strong, 30, 16);
        assert!(
            half_strong[0] < half_base[0],
            "half-transparent ink should be stronger too: {half_base:?} -> {half_strong:?}"
        );
        assert_eq!(half_strong[3], 255);
        // Genuinely coloured fills, warm chromatic tints and both coloured and
        // neutral photographs are byte-for-byte identical at every strength.
        for strength in [0u8, 25, 50, 75, 100] {
            let style = sepia.render_style_with_contrast(strength);
            let styled = scene.render_with_style(&Affine::IDENTITY, full, 1.0, CW, CH, style);
            for (x, y, what) in [
                (35, 5, "red fill"),
                (45, 5, "warm tint"),
                (6, 16, "coloured photo"),
                (18, 16, "neutral grey photo"),
                (42, 16, "transparent fill"),
            ] {
                assert_eq!(
                    pix(&styled, x, y),
                    pix(&base, x, y),
                    "{what} changed at {strength}% contrast"
                );
            }
        }
        // Dark themes brighten white ink instead of darkening it.
        let night = ThemeColors::preset(ThemePreset::Night);
        let dark_base =
            scene.render_with_style(&Affine::IDENTITY, full, 1.0, CW, CH, night.render_style());
        let dark_strong = scene.render_with_style(
            &Affine::IDENTITY,
            full,
            1.0,
            CW,
            CH,
            night.render_style_with_contrast(100),
        );
        assert_eq!(pix(&dark_base, 5, 5), [221, 214, 200, 255]);
        assert_eq!(pix(&dark_strong, 5, 5), [255, 255, 255, 255]);
        let dark_grey_base = pix(&dark_base, 15, 5);
        let dark_grey_strong = pix(&dark_strong, 15, 5);
        assert!(dark_grey_strong[0] > dark_grey_base[0], "night grey should move toward brighter ink: {dark_grey_base:?} -> {dark_grey_strong:?}");
        assert_eq!(
            pix(&dark_strong, 6, 16),
            [20, 180, 220, 255],
            "coloured photo on dark theme is untouched"
        );
        assert_eq!(
            pix(&dark_strong, 18, 16),
            [128, 128, 128, 255],
            "grey photo on dark theme is untouched"
        );
        assert_eq!(
            pix(&dark_strong, 35, 5),
            [220, 30, 40, 255],
            "red fill on dark theme is untouched"
        );
    }

    #[test]
    fn render_with_style_zero_sized_canvas_uses_paper() {
        let scene = Scene {
            draws: Vec::new(),
            images: Vec::new(),
        };
        let style = RenderStyle::new([24, 25, 29], [221, 214, 200]);
        let empty = scene.render_with_style(
            &Affine::IDENTITY,
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            1.0,
            0,
            0,
            style,
        );
        assert_eq!(empty.px.len(), 0);
        let one = scene.render_with_style(
            &Affine::IDENTITY,
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            1.0,
            2,
            2,
            style,
        );
        assert_eq!(pix(&one, 0, 0), [24, 25, 29, 255]);
    }

    #[test]
    fn sample_pdf_renders_themed_pages_and_rotated_page() {
        let Some(pdf) = sample_pdf() else {
            eprintln!("optional KETAB_TEST_PDF fixture not configured; skipping");
            return;
        };
        let sepia = RenderStyle::new([246, 235, 211], [66, 47, 28]);

        // Page 0: text takes the palette, the embedded photograph does not.
        let scene = pdf.scene(0).expect("page 0 scene");
        let ((w, h), m) = pdf.geometry(0).unwrap();
        let (dw, dh) = (w.round() as usize, h.round() as usize);
        let page = Rect::from_xywh(0.0, 0.0, w, h);
        let plain = scene.render(&m, page, 1.0, dw, dh);
        let themed = scene.render_with_style(&m, page, 1.0, dw, dh, sepia);
        assert_eq!(
            plain.px,
            scene
                .render_with_style(&m, page, 1.0, dw, dh, RenderStyle::default())
                .px
        );
        assert_eq!(pix(&plain, 1, 1), [255, 255, 255, 255]);
        assert_eq!(pix(&themed, 1, 1), [246, 235, 211, 255]);
        // Solid ink pixels exist and take each palette (nothing of the page
        // reaches the very corner, which stays paper).
        let count = |c: &Canvas, want: u32| c.px.iter().filter(|&&p| p == want).count();
        assert!(count(&plain, crate::raster::pack_premul(24, 22, 20, 255)) > 100);
        assert!(count(&themed, crate::raster::pack_premul(66, 47, 28, 255)) > 100);
        assert_eq!(
            count(&themed, crate::raster::pack_premul(24, 22, 20, 255)),
            0
        );
        // The JPEG is drawn at PDF x 320..540, y 140.125..263.87, i.e. display
        // rows 590..690 here; every pixel of that region must match exactly.
        let mut different = 0usize;
        let mut total = 0usize;
        for y in 590..690 {
            for x in 330..530 {
                total += 1;
                if plain.px[y * dw + x] != themed.px[y * dw + x] {
                    different += 1;
                }
            }
        }
        assert!(total > 0);
        assert_eq!(
            different, 0,
            "embedded photos must render identically in every theme"
        );

        // Page 1 is `/Rotate 90`: 595x842 becomes 842x595 and the text runs
        // vertically in display space. The palette still applies to ink and
        // paper, the yellow vector box keeps its own colour.
        let scene = pdf.scene(1).expect("page 1 scene");
        let ((w1, h1), m1) = pdf.geometry(1).unwrap();
        assert_eq!((w1, h1), (842.0, 595.0));
        let (dw1, dh1) = (842usize, 595usize);
        let page1 = Rect::from_xywh(0.0, 0.0, w1, h1);
        let plain1 = scene.render(&m1, page1, 1.0, dw1, dh1);
        let themed1 = scene.render_with_style(&m1, page1, 1.0, dw1, dh1, sepia);
        assert_eq!(pix(&plain1, 5, 5), [255, 255, 255, 255]);
        assert_eq!(pix(&themed1, 5, 5), [246, 235, 211, 255]);
        // Interior of the `.9 .9 .3 rg` rectangle: display x 342..642, y 100..400.
        assert_eq!(pix(&plain1, 500, 200), [229, 229, 76, 255]);
        assert_eq!(pix(&themed1, 500, 200), [229, 229, 76, 255]);
        // Solid ink pixels of the rotated heading exist and take each palette.
        let count = |c: &Canvas, want: u32| c.px.iter().filter(|&&p| p == want).count();
        assert!(count(&plain1, crate::raster::pack_premul(24, 22, 20, 255)) > 20);
        assert!(count(&themed1, crate::raster::pack_premul(66, 47, 28, 255)) > 20);
        assert_eq!(
            count(&themed1, crate::raster::pack_premul(24, 22, 20, 255)),
            0
        );
    }

    // -- text search --------------------------------------------------------

    fn check_hit_geometry(pdf: &Pdf, hit: &SearchHit) {
        assert!(
            hit.page < pdf.page_count(),
            "hit page {} out of range",
            hit.page
        );
        let (w, h) = pdf.page_size(hit.page).unwrap();
        assert!(
            !hit.rects.is_empty(),
            "hit without highlight rects: {hit:?}"
        );
        for r in &hit.rects {
            assert!(r.iter().all(|v| v.is_finite()), "non-finite rect {r:?}");
            assert!(r[2] > r[0] && r[3] > r[1], "empty rect {r:?}");
            assert!(
                r[0] >= -2.0 && r[1] >= -2.0 && r[2] <= w + 2.0 && r[3] <= h + 2.0,
                "rect {r:?} outside page {w}x{h}"
            );
        }
        assert!(
            !hit.preview.trim().is_empty(),
            "hit without preview: {hit:?}"
        );
    }

    #[test]
    fn sample_pdf_search_finds_real_words_and_cid_text() {
        let Some(pdf) = sample_pdf() else {
            eprintln!("optional KETAB_TEST_PDF fixture not configured; skipping");
            return;
        };
        assert_eq!(pdf.page_count(), 2);
        let page0 = pdf.doc.page(0).unwrap();
        let spans = content::extract_text(&pdf.doc, &page0).expect("text extraction");
        let joined: String = spans
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        // `/ToUnicode` uses NBSP (U+00A0) for word gaps in the embedded font;
        // like any whitespace it normalizes to a plain space.
        let joined_flat: String = joined.split_whitespace().collect::<Vec<_>>().join(" ");
        // Simple fonts (WinAnsi encoding, no ToUnicode) and the embedded
        // two-byte Type0 font (ToUnicode) all decode.
        for needle in [
            "Ketab PDF test",
            "Helvetica base 14",
            "The quick brown fox jumps over the lazy dog",
            "Times Roman",
            "Courier",
            "Georgia embedded TrueType",
        ] {
            assert!(
                joined_flat.to_lowercase().contains(&needle.to_lowercase()),
                "extracted text lacks {needle:?}: {joined_flat}"
            );
        }
        let cid_span = spans
            .iter()
            .find(|s| s.text.contains("Georgia"))
            .expect("Georgia CID run");
        let cid_flat: String = cid_span
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            cid_flat, "Georgia embedded TrueType 0123456789",
            "ToUnicode CID decoding failed: {joined}"
        );
        assert!(spans
            .iter()
            .all(|s| s.chars.len() == s.text.chars().count()));
        assert!(spans
            .iter()
            .all(|s| s.rect[2] > s.rect[0] && s.rect[3] > s.rect[1]));

        // (a) Discover a real word dynamically from the extracted spans.
        let word = spans
            .iter()
            .flat_map(|s| s.text.split_whitespace())
            .find(|w| w.chars().count() >= 5 && w.chars().all(|c| c.is_ascii_alphabetic()))
            .expect("sample.pdf contains a real word")
            .to_string();
        let hits = pdf.search(&word.to_lowercase());
        assert!(
            !hits.is_empty(),
            "dynamic word {word:?} should be found case-insensitively"
        );
        for h in &hits {
            let expect = word.to_lowercase();
            check_hit_geometry(&pdf, h);
            assert!(
                h.preview.to_lowercase().contains(&expect),
                "preview {:?} should contain {expect:?}",
                h.preview
            );
        }
        eprintln!(
            "dynamic sample.pdf word: {word:?} -> {} hit(s): {:?}",
            hits.len(),
            hits.iter()
                .map(|h| (&h.preview, h.rects.len()))
                .collect::<Vec<_>>()
        );

        // Known words: the quick brown fox is set three times (Helvetica,
        // Times, Courier) and the digits line twice (Helvetica + CID font).
        let quick = pdf.search("quick");
        assert_eq!(quick.len(), 3, "quick: {quick:#?}");
        for h in &quick {
            assert_eq!(h.page, 0);
            assert_eq!(h.rects.len(), 1, "one contiguous run per word: {h:?}");
            check_hit_geometry(&pdf, h);
            assert!(
                h.preview.to_lowercase().contains("quick"),
                "{:?}",
                h.preview
            );
        }
        // Same word on three lines -> highlight boxes must differ in y.
        let ys: Vec<f32> = quick.iter().map(|h| h.rects[0][1]).collect();
        assert!(
            ys[0] < ys[1] && ys[1] < ys[2],
            "reading order top-to-bottom: {ys:?}"
        );
        assert_eq!(pdf.search("QUICK BROWN FOX").len(), 3);
        assert_eq!(pdf.search("jumps over the lazy dog").len(), 3);
        let digits = pdf.search("0123456789");
        assert_eq!(digits.len(), 2, "digits: {digits:#?}");
        for h in &digits {
            check_hit_geometry(&pdf, h);
        }
        let georgia = pdf.search("georgia embedded truetype");
        assert_eq!(georgia.len(), 1, "CID font phrase: {georgia:#?}");
        assert_eq!(georgia[0].page, 0);
        assert!(georgia[0].preview.contains("Georgia embedded TrueType"));

        // Rotated page: the same phrase is vertical in display space.
        let rotated_page = pdf.doc.page(1).unwrap();
        let spans1 =
            content::extract_text(&pdf.doc, &rotated_page).expect("rotated text extraction");
        let line = spans1
            .iter()
            .find(|s| s.text.contains("Rotated"))
            .expect("rotated heading span");
        assert!(
            line.dir[0].abs() < 0.01 && line.dir[1] > 0.99,
            "display direction should be downwards: {:?}",
            line.dir
        );
        let rot = pdf.search("rotated page");
        // The phrase occurs in page 0's caption and as the vertical heading
        // of the rotated page; hits arrive in page order.
        assert_eq!(rot.len(), 2, "rotated phrase: {rot:#?}");
        assert_eq!(rot[0].page, 0);
        assert_eq!(rot[1].page, 1);
        let h = &rot[1];
        assert_eq!(h.page, 1);
        check_hit_geometry(&pdf, h);
        let r = h.rects[0];
        assert!(
            r[3] - r[1] > 2.0 * (r[2] - r[0]),
            "rotated text box should be tall and narrow, got {r:?}"
        );
        assert!(
            r[1] > 60.0 && r[1] < 90.0,
            "text starts at display y=72 (PDF x=72), got {r:?}"
        );
        assert!(
            r[0] > 700.0 && r[2] < 780.0,
            "text column sits near display x=742, got {r:?}"
        );
        assert!(
            h.preview.contains("Rotated page (/Rotate 90)"),
            "{:?}",
            h.preview
        );
        let paren = pdf.search("(/rotate 90)");
        assert_eq!(
            paren.len(),
            1,
            "parentheses and digits on the rotated page: {paren:#?}"
        );
        check_hit_geometry(&pdf, &paren[0]);

        // Hits come back in page order.
        let page_hits = pdf.search("page");
        let pages: Vec<usize> = page_hits.iter().map(|h| h.page).collect();
        assert!(
            pages.windows(2).all(|w| w[0] <= w[1]),
            "page order violated: {pages:?}"
        );
        assert!(pages.contains(&0) && pages.contains(&1), "{pages:?}");
        for h in &page_hits {
            check_hit_geometry(&pdf, h);
        }
        // page_text is the plain-text view of the same extraction.
        let text0 = pdf.page_text(0);
        assert!(
            text0.contains("The quick brown fox jumps over the lazy dog 0123456789"),
            "{text0}"
        );
        assert!(pdf.page_text(1).contains("Rotated page (/Rotate 90)"));
        assert!(pdf.page_text(9).is_empty());
    }

    #[test]
    fn sample_pdf_search_is_case_insensitive_and_empty_query_is_empty() {
        let Some(pdf) = sample_pdf() else {
            eprintln!("optional KETAB_TEST_PDF fixture not configured; skipping");
            return;
        };
        let lower = pdf.search("quick brown fox");
        assert_eq!(lower.len(), 3);
        assert_eq!(lower, pdf.search("QUICK BROWN FOX"));
        assert_eq!(lower, pdf.search("QuIcK bRoWn FoX"));
        let upper_text = pdf.search("pdf test");
        assert_eq!(upper_text.len(), 1);
        assert!(upper_text[0].preview.contains("PDF test"));
        assert_eq!(pdf.search("helvetica base"), pdf.search("HELVETICA BASE"));
        // (c) Empty / whitespace-only queries never match anything.
        assert!(pdf.search("").is_empty());
        assert!(pdf.search("   \t\r\n  ").is_empty());
        assert!(pdf
            .search("this string is not in the sample document")
            .is_empty());
        // A single character finds every occurrence.
        let z = pdf.search("z");
        assert!(!z.is_empty());
        for h in &z {
            check_hit_geometry(&pdf, h);
            assert!(h.preview.to_lowercase().contains('z'));
        }
    }

    #[test]
    fn synthetic_search_matches_chunks_and_joins_lines() {
        let content: &[u8] = b"BT /F1 12 Tf 72 720 Td (The Quick) Tj ET\n\
BT /F1 12 Tf 72 700 Td [(BROWN) -330 (FoX)] TJ ET\n\
BT /F1 12 Tf 72 680 Td (mul) Tj 18 0 Td (ti word) Tj ET\n\
BT /F1 12 Tf 72 660 Td [(Hello) -20 (World)] TJ ET\n\
BT /F1 12 Tf 72 640 Td (Alpha) Tj 40 0 Td (Beta) Tj ET\n\
BT /F1 12 Tf 72 620 Td [(Chunk) -300 (Link)] TJ ET\n\
BT /F1 12 Tf 72 600 Td (aaaa ababab) Tj ET\n\
BT /F1 12 Tf 72 580 Td (caf\xE9) Tj ET\n";
        let pdf = pdf_from_bytes(build_pdf(&[content]));
        let text = pdf.page_text(0);
        eprintln!("synthetic page text:\n{text}");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 8, "{text}");
        assert_eq!(lines[0], "The Quick");
        assert_eq!(
            lines[1], "BROWN FoX",
            "a large TJ adjustment separates words"
        );
        assert_eq!(
            lines[2], "multi word",
            "a run continuing at the pen position joins without a gap"
        );
        assert_eq!(
            lines[3], "HelloWorld",
            "a small kerning adjustment does not split a word"
        );
        assert_eq!(
            lines[4], "Alpha Beta",
            "separately positioned runs with a visible gap get a space"
        );
        assert_eq!(lines[5], "Chunk Link");
        assert_eq!(lines[6], "aaaa ababab");
        assert_eq!(lines[7], "café");

        // Case-insensitive phrase across two TJ chunks of one line: one hit,
        // two highlight rectangles (one per drawn chunk).
        let fox = pdf.search("brown fox");
        assert_eq!(fox.len(), 1, "{fox:#?}");
        assert_eq!(fox[0].page, 0);
        assert_eq!(
            fox[0].rects.len(),
            2,
            "each chunk contributes its own box: {fox:#?}"
        );
        check_hit_geometry(&pdf, &fox[0]);
        assert!(fox[0].preview.contains("BROWN FoX"), "{:?}", fox[0].preview);
        assert!(
            fox[0].rects[0][2] <= fox[0].rects[1][0] + 1.0,
            "boxes are ordered left to right: {:?}",
            fox[0].rects
        );
        assert_eq!(pdf.search("THE QUICK"), pdf.search("the quick"));
        assert_eq!(pdf.search("the quick").len(), 1);

        // Phrase across separate Tj operators on one line.
        let alpha = pdf.search("alpha beta");
        assert_eq!(alpha.len(), 1, "{alpha:#?}");
        assert_eq!(alpha[0].rects.len(), 2);
        check_hit_geometry(&pdf, &alpha[0]);
        let alpha_single = pdf.search("alpha");
        assert_eq!(alpha_single.len(), 1);
        assert_eq!(alpha_single[0].rects.len(), 1);
        // The highlight covers the word, not the rest of the line.
        let w = alpha_single[0].rects[0][2] - alpha_single[0].rects[0][0];
        let whole = alpha[0].rects[1][2] - alpha[0].rects[0][0];
        assert!(w > 5.0 && w < whole, "word box {w} vs line {whole}");
        assert_eq!(pdf.search("beta").len(), 1);

        // Words split across unspaced chunks and kerning pieces remain whole.
        assert_eq!(pdf.search("helloworld").len(), 1);
        assert!(pdf.search("hello world").is_empty());
        assert_eq!(pdf.search("multi word").len(), 1);
        assert_eq!(pdf.search("multiw").len(), 0);
        assert_eq!(pdf.search("chunk link").len(), 1);

        // Accented text from a simple font's WinAnsi encoding, case-folded.
        let cafe = pdf.search("CAFÉ");
        assert_eq!(cafe.len(), 1, "{cafe:#?}");
        assert!(cafe[0].preview.contains("café"), "{:?}", cafe[0].preview);
        check_hit_geometry(&pdf, &cafe[0]);

        // All non-overlapping occurrences: "ab" appears three times in
        // "ababab"; "aba" only once because overlapping starts are skipped.
        let ab = pdf.search("ab");
        let ab_in_last: Vec<&SearchHit> =
            ab.iter().filter(|h| h.preview.contains("ababab")).collect();
        assert_eq!(ab_in_last.len(), 3, "{ab:#?}");
        let xs: Vec<f32> = ab_in_last.iter().map(|h| h.rects[0][0]).collect();
        assert!(
            xs[0] < xs[1] && xs[1] < xs[2],
            "left-to-right hit order: {xs:?}"
        );
        let aba_hits = pdf.search("aba");
        assert_eq!(aba_hits.len(), 1, "non-overlapping: {aba_hits:#?}");
        let aaaa = pdf.search("aa");
        let aaaa_hits: Vec<&SearchHit> =
            aaaa.iter().filter(|h| h.preview.contains("aaaa")).collect();
        assert_eq!(
            aaaa_hits.len(),
            2,
            "aa in aaaa -> two non-overlapping hits: {aaaa_hits:#?}"
        );
        assert!(pdf.search("xyzzy").is_empty());
        assert!(pdf.search("").is_empty());
    }

    #[test]
    fn synthetic_search_multi_page_reading_order_and_empty_query() {
        let p0: &[u8] = b"BT /F1 12 Tf 72 720 Td (First line heading) Tj ET\nBT /F1 12 Tf 72 700 Td (Second line on page) Tj ET";
        let p1: &[u8] = b"BT /F1 12 Tf 72 720 Td (Another Page) Tj ET";
        let pdf = pdf_from_bytes(build_pdf(&[p0, p1]));
        assert_eq!(pdf.page_count(), 2);
        let line = pdf.search("line");
        assert_eq!(line.len(), 2, "{line:#?}");
        assert!(line.iter().all(|h| h.page == 0));
        assert!(
            line[0].rects[0][1] < line[1].rects[0][1],
            "top line comes first: {:?}",
            line
        );
        assert!(line[0].preview.contains("First line heading"));
        assert!(line[1].preview.contains("Second line on page"));
        let page = pdf.search("page");
        assert_eq!(page.len(), 2, "{page:#?}");
        assert_eq!(page[0].page, 0);
        assert_eq!(page[1].page, 1);
        check_hit_geometry(&pdf, &page[0]);
        check_hit_geometry(&pdf, &page[1]);
        assert!(
            page[0].rects[0][0] > 100.0,
            "page on page 0 is in the second column: {:?}",
            page[0]
        );
        assert!(pdf.search("").is_empty());
        assert!(pdf.search("   ").is_empty());
        assert!(
            pdf.search("heading another").is_empty(),
            "phrases do not span lines"
        );
        assert!(pdf.search("heading").len() == 1 && pdf.search("another").len() == 1);
        // Two words divided only by a line break are not joined into a phrase.
        assert!(pdf.search("heading second").is_empty());
    }

    #[test]
    fn search_positions_and_reading_order_follow_all_page_rotations() {
        // Two lines, drawn horizontally in unrotated PDF user space. The same
        // content appears on pages with /Rotate 0, 90, 180 and 270.
        let content: &[u8] = b"BT /F1 12 Tf 72 720 Td (First line) Tj ET\nBT /F1 12 Tf 72 700 Td (Second line) Tj ET";
        let pdf = pdf_from_bytes(build_pdf_rotated(&[
            (content, 0),
            (content, 90),
            (content, 180),
            (content, 270),
        ]));
        assert_eq!(pdf.page_size(0), Some((612.0, 792.0)));
        assert_eq!(pdf.page_size(1), Some((792.0, 612.0)));
        assert_eq!(pdf.page_size(2), Some((612.0, 792.0)));
        assert_eq!(pdf.page_size(3), Some((792.0, 612.0)));

        let heading = pdf.search("first line");
        assert_eq!(heading.len(), 4, "{heading:#?}");
        for (page, h) in heading.iter().enumerate() {
            assert_eq!(h.page, page);
            check_hit_geometry(&pdf, h);
            let r = h.rects[0];
            // Baseline is PDF (72, 720); the 12 pt box reaches about 10.9 pt
            // above and 2.5 pt below the baseline in display units.
            let width = 42.0; // "First line" at 12 pt is ~45.3 pt wide
            match page {
                0 => {
                    assert!(
                        (r[0] - 72.0).abs() < 0.6
                            && r[1] > 58.0
                            && r[1] < 64.0
                            && r[2] > 72.0 + width
                            && r[3] > 72.0
                            && r[3] < 78.0,
                        "{r:?}"
                    );
                }
                1 => {
                    // Rotated clockwise: reads top-to-bottom at display x ~720..731.
                    assert!(
                        r[0] > 715.0 && r[0] < 720.0 && r[2] > 728.0 && r[2] < 733.0,
                        "{r:?}"
                    );
                    assert!(
                        (r[1] - 72.0).abs() < 0.6
                            && r[3] > 72.0 + width
                            && r[3] < 72.0 + width + 4.0,
                        "{r:?}"
                    );
                    assert!(
                        r[3] - r[1] > (r[2] - r[0]) * 3.0,
                        "vertical run expected: {r:?}"
                    );
                }
                2 => {
                    assert!(
                        r[0] < 540.0 - width
                            && r[0] > 540.0 - width - 4.0
                            && (r[2] - 540.0).abs() < 0.6,
                        "{r:?}"
                    );
                    assert!(
                        r[1] > 715.0 && r[1] < 720.0 && r[3] > 728.0 && r[3] < 733.0,
                        "{r:?}"
                    );
                }
                _ => {
                    // /Rotate 270: reads bottom-to-top; the top of the glyphs
                    // faces display left, so the column sits at x ~61..75.
                    assert!(
                        r[0] > 58.0 && r[0] < 64.0 && r[2] > 72.0 && r[2] < 78.0,
                        "{r:?}"
                    );
                    assert!(
                        (r[3] - 540.0).abs() < 0.6
                            && r[1] < 540.0 - width
                            && r[1] > 540.0 - width - 4.0,
                        "{r:?}"
                    );
                    assert!(
                        r[3] - r[1] > (r[2] - r[0]) * 3.0,
                        "vertical run expected: {r:?}"
                    );
                }
            }
        }
        // Reading order of lines follows the original text flow on every
        // rotation: top-to-bottom, right-to-left columns, bottom-to-top, or
        // left-to-right columns respectively.
        let lines = pdf.search("line");
        assert_eq!(lines.len(), 8, "{lines:#?}");
        for page in 0..4 {
            let a = &lines[page * 2];
            let b = &lines[page * 2 + 1];
            assert_eq!((a.page, b.page), (page, page));
            assert!(
                a.preview.contains("First line") && b.preview.contains("Second line"),
                "{a:?} {b:?}"
            );
            let (ra, rb) = (a.rects[0], b.rects[0]);
            let ok = match page {
                0 => ra[1] < rb[1], // unrotated: top-to-bottom
                1 => ra[0] > rb[0], // /Rotate 90: columns read right-to-left
                2 => ra[1] > rb[1], // /Rotate 180: lines read bottom-to-top
                _ => ra[0] < rb[0], // /Rotate 270: columns read left-to-right
            };
            assert!(
                ok,
                "reading order on /Rotate page {page}: first={ra:?} second={rb:?}"
            );
        }
    }

    #[test]
    fn search_uses_font_encoding_differences_ucs2_and_ligature_maps() {
        let cmap: &[u8] = b"/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n4 beginbfchar\n<0001> <006F>\n<0005> <0063>\n<0006> <0065>\n<0010> <006600660069>\nendbfchar\nendcmap\nend\nend\n";
        let content: &[u8] = b"BT /F2 12 Tf 72 720 Td (AB) Tj ET\n\
BT /F3 12 Tf 72 700 Td <00480065006C006C006F> Tj ET\n\
BT /F4 12 Tf 72 680 Td <0001001000050006> Tj ET\n\
BT /T3 12 Tf 72 660 Td (Hidden) Tj ET\n";
        let mut pairs: Vec<(u32, Vec<u8>)> = Vec::new();
        pairs.push((1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()));
        pairs.push((2, b"<< /Type /Pages /Kids [ 4 0 R ] /Count 1 >>".to_vec()));
        pairs.push((
            3,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        ));
        pairs.push((4, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F2 6 0 R /F3 8 0 R /F4 10 0 R /T3 13 0 R >> >> /Contents 5 0 R >>".to_vec()));
        pairs.push((5, stream_obj(content)));
        pairs.push((6, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding /Differences [ 65 /Aacute /eacute ] >> >>".to_vec()));
        pairs.push((8, b"<< /Type /Font /Subtype /Type0 /BaseFont /UCS2Test /Encoding /UniGB-UCS2-H /DescendantFonts [ 9 0 R ] >>".to_vec()));
        pairs.push((
            9,
            b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /UCS2Test /DW 500 >>".to_vec(),
        ));
        pairs.push((10, b"<< /Type /Font /Subtype /Type0 /BaseFont /LigatureTest /Encoding /Identity-H /ToUnicode 11 0 R /DescendantFonts [ 12 0 R ] >>".to_vec()));
        pairs.push((11, stream_obj(cmap)));
        pairs.push((
            12,
            b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /LigatureTest /DW 500 >>".to_vec(),
        ));
        pairs.push((13, b"<< /Type /Font /Subtype /Type3 /FontBBox [0 0 0 0] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << >> /Encoding << >> /FirstChar 0 /LastChar 0 /Widths [0] >>".to_vec()));
        let pdf = pdf_from_bytes(assemble_pdf(objects_from(pairs), 1));
        let text = pdf.page_text(0);
        eprintln!("font encodings page text:\n{text}");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "Type3 text is skipped: {text}");
        // `/Differences` overrides the base encoding for codes 65 and 66.
        assert_eq!(lines[0], "Áé");
        assert_eq!(pdf.search("áé").len(), 1);
        assert!(pdf.search("AB").is_empty());
        // UCS-2 CMap without /ToUnicode: the codes are the Unicode values.
        assert_eq!(lines[1], "Hello");
        assert_eq!(pdf.search("HELLO").len(), 1);
        // /ToUnicode may expand one glyph into several characters (ffi ligature).
        assert_eq!(lines[2], "office");
        let office = pdf.search("office");
        assert_eq!(office.len(), 1, "{office:#?}");
        check_hit_geometry(&pdf, &office[0]);
        assert_eq!(office[0].rects.len(), 1);
        assert_eq!(pdf.search("fice").len(), 1);
        assert!(
            pdf.search("hidden").is_empty(),
            "Type3 glyphs are not extracted"
        );
    }

    #[test]
    fn search_tolerates_empty_malformed_and_unmapped_pages() {
        // Objects: 1 catalog, 2 pages, 3 Helvetica font.
        // 4: page without any /Contents (empty page).
        // 6: page whose only stream uses a broken FlateDecode filter.
        // 8: page with garbage operators around a valid line.
        // 10: page with a Type0 Identity-H font that has no /ToUnicode.
        let mut pairs: Vec<(u32, Vec<u8>)> = Vec::new();
        pairs.push((1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()));
        pairs.push((
            2,
            b"<< /Type /Pages /Kids [ 4 0 R 6 0 R 8 0 R ] /Count 3 >>".to_vec(),
        ));
        pairs.push((
            3,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        ));
        pairs.push((4, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> >>".to_vec()));
        pairs.push((6, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 7 0 R >>".to_vec()));
        pairs.push((7, {
            let mut s = b"<< /Length 16 /Filter /FlateDecode >>\nstream\n".to_vec();
            s.extend_from_slice(&[
                0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0xFF, 0x13, 0x37, 0x80, 0x91, 0xAB, 0xCD, 0xEE, 0xEE,
                0x11, 0x22,
            ]);
            s.extend_from_slice(b"\nendstream");
            s
        }));
        pairs.push((8, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R /F2 5 0 R >> >> /Contents 9 0 R >>".to_vec()));
        let mut hostile: Vec<u8> =
            b"]]] ) () > /Bad 1 Tj TJ ' \" ET Q Q Q Q Q T* f S B n re W h\r\n".to_vec();
        hostile.extend_from_slice(b"BT /F1 12 Tf 72 700 Td [(Survivor) -333 (Text)] TJ ET\r\n");
        hostile.extend_from_slice(b"BT /F2 12 Tf 72 680 Td <00480065006C006C006F> Tj ET\r\n");
        hostile.extend_from_slice(b"BT /Missing 12 Tf (Invisible) Tj ET\r\n");
        hostile.extend_from_slice(b"q q q 0 0 0 0 0 cm BT /F1 0 Tf (Zero) Tj ET Q Q Q\r\n");
        hostile.extend_from_slice(&[
            0xFF, 0xFE, 0x00, 0x01, b'(', b'u', b'n', b't', b'e', b'r', b'm', b'i', b'n', b'a',
            b't', b'e', b'd',
        ]);
        pairs.push((9, stream_obj(&hostile)));
        pairs.push((5, b"<< /Type /Font /Subtype /Type0 /BaseFont /MysteryCID /Encoding /Identity-H /DescendantFonts [ 11 0 R ] >>".to_vec()));
        pairs.push((
            11,
            b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /MysteryCID /DW 500 >>".to_vec(),
        ));
        let pdf = pdf_from_bytes(assemble_pdf(objects_from(pairs), 1));
        assert_eq!(pdf.page_count(), 3);

        // Empty page, undecodable page, page with only unmapped CID glyphs:
        // searching them yields nothing and never panics.
        assert!(pdf.page_text(0).is_empty());
        assert!(pdf.page_text(1).is_empty());
        let text2 = pdf.page_text(2);
        assert!(text2.contains("Survivor Text"), "{text2}");
        // The Type0 font has no Unicode mapping: its codes are skipped, not guessed.
        assert!(
            !text2.contains("Hello"),
            "unmapped CID codes must not be guessed: {text2}"
        );
        // A missing font resource and zero font size drop their runs.
        assert!(
            !text2.contains("Invisible") && !text2.contains("Zero"),
            "{text2}"
        );
        let hits = pdf.search("survivor text");
        assert_eq!(hits.len(), 1, "{hits:#?}");
        assert_eq!(hits[0].page, 2);
        check_hit_geometry(&pdf, &hits[0]);
        assert!(hits[0].rects.len() >= 1);
        assert!(pdf.search("hello").is_empty());
        assert!(pdf.search("invisible").is_empty());
        assert!(pdf.search("zero").is_empty());
        // Searching the whole broken document neither errors nor reports hits
        // on the empty pages.
        assert!(pdf.search("anything").is_empty());
        // Out-of-range page text is empty rather than panicking.
        assert!(pdf.page_text(99).is_empty());
    }

    #[test]
    fn words_expose_ordered_text_and_page_geometry_for_selection() {
        let pdf = pdf_from_bytes(build_pdf(&[
            b"BT /F1 12 Tf 72 720 Td (Hello, bright world!) Tj 0 -20 Td (Second line.) Tj ET",
            b"BT /F1 12 Tf 72 720 Td (Page two words) Tj ET",
        ]));
        let first = pdf.words(0);
        let texts: Vec<&str> = first.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["Hello,", "bright", "world!", "Second", "line."],
            "{first:#?}"
        );
        assert_eq!(first[0].line, first[1].line);
        assert_eq!(
            first[4].line, first[3].line,
            "both words of the second visual line share its line id"
        );
        assert!(
            first[3].line > first[0].line,
            "second baseline is a new visual line"
        );
        for word in &first {
            assert!(
                !word.rects.is_empty(),
                "each selectable word has geometry: {word:?}"
            );
            for r in &word.rects {
                assert!(
                    r[0] >= 0.0
                        && r[1] >= 0.0
                        && r[2] <= 612.0
                        && r[3] <= 792.0
                        && r[2] > r[0]
                        && r[3] > r[1],
                    "{word:?}"
                );
            }
        }
        // Words advance left-to-right on a line and never swap logical order.
        let first_line: Vec<_> = first.iter().filter(|w| w.line == first[0].line).collect();
        for pair in first_line.windows(2) {
            assert!(pair[0].rects[0][0] < pair[1].rects[0][0], "{pair:?}");
        }
        // Vertically the next line is below the first in top-left display space.
        assert!(first[3].rects[0][1] > first[0].rects[0][1]);
        assert_eq!(
            pdf.words(1)
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>(),
            vec!["Page", "two", "words"]
        );
        // The drawing location of "Hello," maps inside its returned box.
        let r = first[0].rects[0];
        assert!(
            r[0] <= 72.5 && r[2] >= 80.0,
            "word starts near the text origin: {r:?}"
        );
        assert!(pdf.words(99).is_empty());
        // Image-only/empty content has no selectable words.
        let blank = pdf_from_bytes(build_pdf(&[b"q Q"]));
        assert!(blank.words(0).is_empty());
    }

    // -- table of contents --------------------------------------------------

    #[test]
    fn toc_reads_nested_outlines_explicit_and_named_destinations() {
        let content =
            |label: &str| stream_obj(format!("BT /F1 12 Tf 72 720 Td ({label}) Tj ET").as_bytes());
        let mut pairs: Vec<(u32, Vec<u8>)> = Vec::new();
        pairs.push((1, b"<< /Type /Catalog /Pages 2 0 R /Outlines 20 0 R /Dests 30 0 R /Names << /Dests 40 0 R >> >>".to_vec()));
        pairs.push((
            2,
            b"<< /Type /Pages /Kids [ 4 0 R 6 0 R 8 0 R ] /Count 3 >>".to_vec(),
        ));
        pairs.push((
            3,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        ));
        for (i, page) in [4u32, 6, 8].iter().enumerate() {
            pairs.push((*page, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>", page + 1).into_bytes()));
            pairs.push((page + 1, content(&format!("Page number {}", i + 1))));
        }
        pairs.push((
            20,
            b"<< /Type /Outlines /First 21 0 R /Last 24 0 R /Count 7 >>".to_vec(),
        ));
        pairs.push((21, b"<< /Title (Chapter One) /Parent 20 0 R /Next 22 0 R /First 25 0 R /Last 27 0 R /Count 4 /Dest [ 6 0 R /XYZ 0 792 null ] >>".to_vec()));
        pairs.push((22, b"<< /Title <FEFF0043006800610070007400650072002000540077006F002000E9> /Parent 20 0 R /Prev 21 0 R /Next 23 0 R /A << /S /GoTo /D /chap3 >> >>".to_vec()));
        pairs.push((23, b"<< /Title (Broken target) /Parent 20 0 R /Prev 22 0 R /Next 24 0 R /Dest [ 999 0 R /Fit ] >>".to_vec()));
        pairs.push((24, b"<< /Title (External link) /Parent 20 0 R /Prev 23 0 R /A << /S /URI /URI (https://example.invalid/) >> >>".to_vec()));
        pairs.push((25, b"<< /Title (Section 1.1) /Parent 21 0 R /Next 26 0 R /A << /S /GoTo /D [ 4 0 R /FitH 792 ] >> >>".to_vec()));
        pairs.push((26, b"<< /Title (Section 1.2 named via name tree) /Parent 21 0 R /Prev 25 0 R /Next 27 0 R /Dest (deep) >>".to_vec()));
        // /Next points back at an already visited item (cycle) and the
        // destination is an out-of-range integer page: it must be clamped.
        pairs.push((
            27,
            b"<< /Title (Clamped) /Parent 21 0 R /Prev 26 0 R /Next 21 0 R /Dest [ 99 /Fit ] >>"
                .to_vec(),
        ));
        pairs.push((
            30,
            b"<< /chap3 << /D [ 8 0 R /Fit ] >> /intro [ 4 0 R /Fit ] >>".to_vec(),
        ));
        pairs.push((40, b"<< /Kids [ 41 0 R 42 0 R ] >>".to_vec()));
        pairs.push((41, b"<< /Limits [ (alpha) (deep) ] /Names [ (alpha) [ 4 0 R /Fit ] (deep) [ 8 0 R /XYZ null null null ] ] >>".to_vec()));
        pairs.push((
            42,
            b"<< /Limits [ (zulu) (zulu) ] /Names [ (zulu) [ 6 0 R /Fit ] ] >>".to_vec(),
        ));
        let pdf = pdf_from_bytes(assemble_pdf(objects_from(pairs), 1));
        assert_eq!(pdf.page_count(), 3);
        let toc = pdf.toc();
        eprintln!("synthetic toc: {toc:#?}");
        let expected = vec![
            TocEntry::new("Chapter One", 1, 0),
            TocEntry::new("Section 1.1", 0, 1),
            TocEntry::new("Section 1.2 named via name tree", 2, 1),
            TocEntry::new("Clamped", 2, 1),
            TocEntry::new("Chapter Two é", 2, 0),
        ];
        assert_eq!(toc, expected);
        assert!(toc.iter().all(|e| e.page < pdf.page_count()));
    }

    #[test]
    fn toc_is_empty_and_safe_for_absent_or_malformed_outlines() {
        // No /Outlines at all.
        let plain = pdf_from_bytes(build_pdf(&[
            b"BT /F1 12 Tf 72 720 Td (No outline here) Tj ET",
        ]));
        assert!(plain.toc().is_empty());

        // Dangling /Outlines reference, then a cyclic outline: both yield no
        // entries and must terminate.
        let mut pairs: Vec<(u32, Vec<u8>)> = Vec::new();
        pairs.push((
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 9 0 R >>".to_vec(),
        ));
        pairs.push((2, b"<< /Type /Pages /Kids [ 4 0 R ] /Count 1 >>".to_vec()));
        pairs.push((
            3,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ));
        pairs.push((4, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>".to_vec()));
        pairs.push((5, stream_obj(b"BT /F1 12 Tf 72 720 Td (Cyclic) Tj ET")));
        let dangling = pdf_from_bytes(assemble_pdf(objects_from(pairs.clone()), 1));
        assert!(dangling.toc().is_empty());
        // Replace obj 1 with a catalog whose outline tree loops on itself.
        pairs[0] = (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 21 0 R >>".to_vec(),
        );
        pairs.push((21, b"<< /Type /Outlines /First 22 0 R >>".to_vec()));
        pairs.push((
            22,
            b"<< /Title (Loops forever) /Next 22 0 R /First 22 0 R /Dest [ 4 0 R /Fit ] >>"
                .to_vec(),
        ));
        let cyclic = pdf_from_bytes(assemble_pdf(objects_from(pairs.clone()), 1));
        // The first visit yields one entry; the self-links are then ignored.
        assert_eq!(cyclic.toc(), vec![TocEntry::new("Loops forever", 0, 0)]);
        // /Outlines that is not a dictionary, and an empty Title.
        pairs[0] = (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 5 0 R >>".to_vec(),
        );
        let not_a_dict = pdf_from_bytes(assemble_pdf(objects_from(pairs.clone()), 1));
        assert!(not_a_dict.toc().is_empty());
        pairs[0] = (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 23 0 R >>".to_vec(),
        );
        pairs.push((23, b"<< /Type /Outlines /First 24 0 R >>".to_vec()));
        pairs.push((
            24,
            b"<< /Title () /Next 25 0 R /Dest [ 4 0 R /Fit ] >>".to_vec(),
        ));
        pairs.push((25, b"<< /Title (   ) /Dest [ 4 0 R /Fit ] >>".to_vec()));
        let empty_titles = pdf_from_bytes(assemble_pdf(objects_from(pairs), 1));
        assert!(empty_titles.toc().is_empty());
    }

    #[test]
    fn sample_pdf_toc_is_valid_if_present() {
        let Some(pdf) = sample_pdf() else {
            eprintln!("optional KETAB_TEST_PDF fixture not configured; skipping");
            return;
        };
        let toc = pdf.toc();
        eprintln!("sample.pdf toc ({} entries): {toc:?}", toc.len());
        for e in &toc {
            assert!(e.page < pdf.page_count());
            assert!(!e.title.trim().is_empty());
        }
    }
}
