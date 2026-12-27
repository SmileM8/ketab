//! EPUB support: chapters are parsed from their XHTML, laid out as pages of
//! lines (text is drawn from real glyph outlines, so zooming stays sharp) and
//! embedded images are placed at a sensible, aspect-correct display size.
//!
//! The module is self-contained: `open_styled` parses the package, decodes
//! every referenced bitmap at most once and reflows the whole book with the
//! supplied [`EpubStyle`]. `scene()` builds theme-independent vector scenes in
//! the 1000x1400 display page coordinate space; `search()` and `toc()` expose
//! document-wide navigation data without rasterizing or building glyph paths.

use crate::pdf::font::{face_for_family, Family};
use crate::pdf::{Draw, Scene, SceneImage};
use crate::raster::{Affine, Path, Pixmap, Pt, Rect};
use crate::search::{collapse_whitespace, preview_around, SearchHit};
use crate::toc::TocEntry;
use crate::util::Cache;
use crate::zip::Archive;
use ab_glyph::Font;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub const PAGE_W: f32 = 1000.0;
pub const PAGE_H: f32 = 1400.0;
const MARGIN_X: f32 = 90.0;
const MARGIN_TOP: f32 = 80.0;
const MARGIN_BOTTOM: f32 = 90.0;
const BODY_SIZE: f32 = 30.0;
const DEFAULT_LINE_SPACING: f32 = 1.42;
const DEFAULT_PARAGRAPH_SPACING: f32 = 4.0;

/// Word space as a fraction of the following word's font size (historical
/// layout constant, kept so default output stays close to the original).
const SPACE_EM: f32 = 0.28;
/// Baseline position as a fraction of the line height. `1.08 / 1.42` keeps the
/// historical baseline for the default line spacing of 1.42 and scales it
/// proportionally for other spacings.
const BASELINE_RATIO: f32 = 1.08 / 1.42;

/// In-flow images whose largest natural edge is at most this many pixels are
/// treated as decoration (rules, bullets, ornaments) and kept at natural size.
const DECORATIVE_MAX_PX: f32 = 100.0;
/// Largest upscale allowed for a real illustration that sits in the text flow.
const MAX_ILLUSTRATION_UPSCALE: f32 = 1.3;
/// Breathing room around a standalone (non-cover) image page.
const SOLO_PAD: f32 = 24.0;
/// Gap after an in-flow image, as a fraction of the base font size.
const IMAGE_GAP_FACTOR: f32 = 0.6;
const PREVIEW_CHARS: usize = 72;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Typography and resolved faces for reflowing an EPUB. Layout is rebuilt by
/// reopening the book, so there is no runtime restyling state to synchronise.
#[derive(Clone)]
pub struct EpubStyle {
    pub body: ab_glyph::FontArc,
    pub bold: ab_glyph::FontArc,
    pub italic: ab_glyph::FontArc,
    pub bold_italic: ab_glyph::FontArc,
    /// Base body size in page units.
    pub font_size: f32,
    /// Line height multiplier.
    pub line_spacing: f32,
    /// Extra page units inserted between adjacent glyphs (including words).
    pub letter_spacing: f32,
    /// Extra page units inserted after each laid-out line or block.
    pub paragraph_spacing: f32,
}

impl Default for EpubStyle {
    fn default() -> Self {
        Self {
            body: face_for_family(Family::Serif, false, false),
            bold: face_for_family(Family::Serif, true, false),
            italic: face_for_family(Family::Serif, false, true),
            bold_italic: face_for_family(Family::Serif, true, true),
            font_size: BODY_SIZE,
            line_spacing: DEFAULT_LINE_SPACING,
            letter_spacing: 0.0,
            paragraph_spacing: DEFAULT_PARAGRAPH_SPACING,
        }
    }
}

/// What a canonical anchor token points at in a laid-out book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorKind {
    /// A word (or a character-split piece of a long word) from the source text.
    Word,
    /// An image occurrence: cover, standalone plate or inline illustration.
    Image,
}

/// Where a canonical anchor token currently falls in the fixed-page layout.
///
/// All geometry is in fixed page units (the `0..1000` by `0..1400` coordinate
/// space of [`Epub::scene`]), so callers can scroll to or focus the exact word
/// or image without another layout pass. A token captured under other
/// typography or in Flow mode relocates to the page and box of the current
/// layout that holds the same source word or image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchorLocation {
    /// Zero-based fixed page index in this layout (`0..Epub::page_count()`).
    pub page: usize,
    /// Original fixed page index the anchored content came from. For a fixed
    /// layout this equals `page`.
    pub source_page: usize,
    /// Ink box of the anchored word/fragment or image as `[x0, y0, x1, y1]`.
    /// For text this is the laid-out word piece that contains the token's
    /// character offset.
    pub rect: [f32; 4],
    /// Box of the whole laid-out line (text) or image block as
    /// `[x0, y0, x1, y1]`. For a single-word line or an image this equals
    /// `rect`.
    pub line_rect: [f32; 4],
    /// Horizontal focus/scroll point: left edge of `rect`.
    pub x: f32,
    /// Vertical focus/scroll point: vertical centre of the line/image block.
    pub y: f32,
    /// Baseline of the anchored text line in page units; for images, the
    /// bottom edge of the image box.
    pub baseline: f32,
    /// Whether the token resolved to text or an image.
    pub kind: AnchorKind,
}

pub struct Epub {
    chapters: Vec<Chapter>,
    /// (chapter, page inside the chapter)
    pub pages: Vec<(u32, u32)>,
    pub title: String,
    pub author: Option<String>,
    cover: Option<Arc<Pixmap>>,
    fonts: Fonts,
    scenes: Mutex<Cache<usize, Arc<Scene>>>,
    /// Built on first search so opening a book only pays for layout.
    search_cache: OnceLock<Vec<PageSearch>>,
    toc_entries: Vec<TocEntry>,
    /// Built on first anchor lookup: canonical word/image ordinal -> layout
    /// position in this fixed-page layout.
    anchor_index: OnceLock<AnchorIndex>,
}

impl Epub {
    #[allow(dead_code)]
    pub fn open(path: &std::path::Path) -> Result<Epub, String> {
        Self::open_styled(path, &EpubStyle::default())
    }

    pub fn open_styled(path: &std::path::Path, style: &EpubStyle) -> Result<Epub, String> {
        let zip = Archive::open(path)?;
        let index = ZipIndex::new(&zip);
        let fonts = Fonts::new(style);

        let container_idx = index.find("META-INF/container.xml").ok_or("EPUB has no META-INF/container.xml")?;
        let container = String::from_utf8_lossy(&zip.read(container_idx)?).into_owned();
        let opf_path = find_attr_in(&container, "rootfile", "full-path").ok_or("EPUB container lists no package")?;
        let opf_path = resolve_href("", &opf_path);
        let opf_idx = index.find(&opf_path).ok_or("EPUB package not found")?;
        let opf = String::from_utf8_lossy(&zip.read(opf_idx)?).into_owned();

        let title = extract_tag_texts(&opf, "title")
            .into_iter()
            .next()
            .unwrap_or_else(|| crate::util::stem(path));
        let authors: Vec<String> = extract_tag_texts(&opf, "creator");
        let author = if authors.is_empty() { None } else { Some(authors.join(", ")) };

        // Manifest: reading order, media types, EPUB3 properties and cover ids.
        let mut manifest: Vec<ManifestItem> = Vec::new();
        let mut manifest_by_id: HashMap<String, usize> = HashMap::new();
        for item in elements(&opf, "item") {
            let id = xml_attr(&item, "id").unwrap_or("").trim().to_string();
            let href = xml_attr(&item, "href").unwrap_or("").trim().to_string();
            let media_type = xml_attr(&item, "media-type").unwrap_or("").trim().to_ascii_lowercase();
            let properties = xml_attr(&item, "properties").unwrap_or("").to_string();
            if !id.is_empty() {
                manifest_by_id.insert(id.clone(), manifest.len());
            }
            manifest.push(ManifestItem { id, href, media_type, properties });
        }

        // Spine gives the reading order (including `linear="no"` cover pages,
        // which readers still show first).
        let mut order: Vec<(Option<usize>, String)> = Vec::new();
        for itemref in elements(&opf, "itemref") {
            let Some(idref) = xml_attr(&itemref, "idref").map(str::trim).filter(|s| !s.is_empty()) else { continue; };
            match manifest_by_id.get(idref) {
                Some(&mi) => order.push((Some(mi), manifest[mi].href.clone())),
                None => order.push((None, idref.to_string())),
            }
        }
        if order.is_empty() {
            // Some books have no spine; use all XHTML items in natural order.
            let mut fallback: Vec<(usize, String)> = manifest
                .iter()
                .enumerate()
                .filter(|(_, m)| m.media_type.contains("html"))
                .map(|(i, m)| (i, m.href.clone()))
                .collect();
            fallback.sort_by(|a, b| crate::util::natural_cmp(&a.1, &b.1));
            order = fallback.into_iter().map(|(i, href)| (Some(i), href)).collect();
        }

        // Cover discovery: EPUB3 `properties="cover-image"`, EPUB2
        // `<meta name="cover" content="id">`, guide `<reference type="cover">`,
        // then manifest items that look like a cover; a final fallback after
        // layout uses the first image-only / first large image chapter.
        let mut cover_image: Option<usize> = None;
        let mut cover_page: Option<usize> = None;

        for m in &manifest {
            if m.properties.split_whitespace().any(|p| p.eq_ignore_ascii_case("cover-image")) {
                if let Some(e) = index.find(&resolve_href(&opf_path, &m.href)) {
                    cover_image = Some(e);
                    break;
                }
            }
        }
        if cover_image.is_none() && cover_page.is_none() {
            for meta in elements(&opf, "meta") {
                let is_cover = xml_attr(&meta, "name").map(|v| v.trim().eq_ignore_ascii_case("cover")).unwrap_or(false);
                if !is_cover {
                    continue;
                }
                let Some(content) = xml_attr(&meta, "content").map(str::trim).filter(|v| !v.is_empty()) else { continue; };
                let by_id = manifest_by_id
                    .get(content)
                    .copied()
                    .or_else(|| manifest.iter().position(|m| m.id.eq_ignore_ascii_case(content)));
                if let Some(mi) = by_id {
                    let m = &manifest[mi];
                    if let Some(e) = index.find(&resolve_href(&opf_path, &m.href)) {
                        if is_raster_media(&m.media_type) || is_raster_ext(&m.href) {
                            cover_image = Some(e);
                        } else {
                            cover_page = Some(e);
                        }
                        break;
                    }
                } else if let Some(e) = index.find(&resolve_href(&opf_path, content)) {
                    if is_raster_ext(&zip.entries[e].name) {
                        cover_image = Some(e);
                    } else {
                        cover_page = Some(e);
                    }
                    break;
                }
            }
        }
        if cover_image.is_none() && cover_page.is_none() {
            for reference in elements(&opf, "reference") {
                let ty = xml_attr(&reference, "type").map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
                if ty != "cover" && ty != "cover-image" && ty != "coverimage" {
                    continue;
                }
                let Some(href) = xml_attr(&reference, "href").map(str::trim).filter(|s| !s.is_empty()) else { continue; };
                let Some(e) = index.find(&resolve_href(&opf_path, href)) else { continue; };
                if ty.contains("image") || is_raster_ext(&zip.entries[e].name) {
                    cover_image = Some(e);
                } else {
                    cover_page = Some(e);
                }
                break;
            }
        }
        if cover_image.is_none() {
            for m in &manifest {
                if !(is_raster_media(&m.media_type) || is_raster_ext(&m.href)) {
                    continue;
                }
                let id_l = m.id.to_ascii_lowercase();
                let href_l = m.href.to_ascii_lowercase();
                if id_l.contains("cover") || href_l.contains("cover") {
                    if let Some(e) = index.find(&resolve_href(&opf_path, &m.href)) {
                        cover_image = Some(e);
                        break;
                    }
                }
            }
        }

        let spine_toc = elements(&opf, "spine").into_iter().find_map(|a| xml_attr(&a, "toc").map(str::to_string));
        let (raw_toc, toc_doc_path) = parse_toc_source(&zip, &index, &opf_path, &manifest, spine_toc.as_deref());

        let mut chapters: Vec<Chapter> = Vec::new();
        let mut chapter_entries: Vec<usize> = Vec::new();
        let mut pages: Vec<(u32, u32)> = Vec::new();
        let mut seen = vec![false; zip.entries.len()];
        let mut images: HashMap<usize, Option<Arc<Pixmap>>> = HashMap::new();
        let mut cover_page_chapter: Option<usize> = None;

        for (mi, href) in order {
            let entry_idx = match index.find(&resolve_href(&opf_path, &href)) {
                Some(i) => i,
                None => continue,
            };
            if seen[entry_idx] {
                continue;
            }
            seen[entry_idx] = true;
            let base = zip.entries[entry_idx].name.clone();
            let mime = mi.map(|i| manifest[i].media_type.as_str()).unwrap_or("");
            let is_cover_page = cover_page == Some(entry_idx);
            let is_cover_image = cover_image == Some(entry_idx);

            let chapter = if is_svg_item(&base, mime) {
                let Ok(data) = zip.read(entry_idx) else { continue; };
                layout_chapter(&data, &base, &zip, &index, &fonts, &mut images, is_cover_page, cover_image)
            } else if is_raster_item(&base, mime) {
                match raster_image_chapter(&zip, &mut images, entry_idx, is_cover_image) {
                    Some(c) => c,
                    None => continue,
                }
            } else {
                let Ok(data) = zip.read(entry_idx) else { continue; };
                layout_chapter(&data, &base, &zip, &index, &fonts, &mut images, is_cover_page, cover_image)
            };

            let is_cover_chapter = chapter.is_cover || is_cover_page;
            let chapter_index = chapters.len() as u32;
            for page_index in 0..chapter.pages.len().max(1) {
                pages.push((chapter_index, page_index as u32));
            }
            chapter_entries.push(entry_idx);
            if is_cover_chapter && cover_page_chapter.is_none() {
                cover_page_chapter = Some(chapters.len());
            }
            chapters.push(chapter);
        }

        if pages.is_empty() {
            return Err("EPUB contains no readable chapters".into());
        }

        // Library cover: the metadata cover image decoded once, or the first
        // image of an image-only / cover chapter as a fallback.
        let mut cover: Option<Arc<Pixmap>> = cover_image.and_then(|e| image_for(&zip, &mut images, e));
        if cover.is_none() {
            if let Some(ci) = cover_page_chapter {
                if let Some(p) = first_image_pix(&chapters[ci]) {
                    cover = Some(p);
                }
            }
        }
        if cover.is_none() {
            for ch in &chapters {
                let has_text = ch.items.iter().any(|it| matches!(it, Item::Line(l) if !l.words.is_empty()));
                if let Some(im) = ch.items.iter().find_map(|it| match it { Item::Image(im) => Some(im), _ => None }) {
                    if ch.is_cover || !has_text || im.solo {
                        cover = Some(im.pix.clone());
                        break;
                    }
                }
            }
        }
        if cover.is_none() {
            'outer: for ch in &chapters {
                for it in &ch.items {
                    if let Item::Image(im) = it {
                        if im.pix.w.max(im.pix.h) >= 400 {
                            cover = Some(im.pix.clone());
                            break 'outer;
                        }
                    }
                }
            }
        }

        // Table of contents: map each raw target to the first page of its
        // spine chapter in the current layout.
        let mut chapter_by_entry: HashMap<usize, usize> = HashMap::with_capacity(chapter_entries.len());
        for (ci, &entry) in chapter_entries.iter().enumerate() {
            chapter_by_entry.insert(entry, ci);
        }
        let mut first_page = vec![usize::MAX; chapters.len()];
        for (page_idx, &(ci, _)) in pages.iter().enumerate() {
            let slot = &mut first_page[ci as usize];
            if *slot == usize::MAX {
                *slot = page_idx;
            }
        }
        let toc_entries = build_toc(&raw_toc, &toc_doc_path, &opf_path, &index, &chapter_by_entry, &first_page, pages.len());

        // Canonical anchor ordinals depend only on the source text/images in
        // reading order, never on font metrics, spacing or pagination.
        assign_canonical_anchors(&mut chapters);

        Ok(Epub {
            chapters,
            pages,
            title,
            author,
            cover,
            fonts,
            scenes: Mutex::new(Cache::new(8)),
            search_cache: OnceLock::new(),
            toc_entries,
            anchor_index: OnceLock::new(),
        })
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Theme-independent vector scene for a global page index. Text is drawn
    /// with achromatic black-ish fills so the renderer can remap ink/paper.
    pub fn scene(&self, index: usize) -> Result<Arc<Scene>, String> {
        if let Ok(mut guard) = self.scenes.lock() {
            if let Some(s) = guard.get(&index) {
                return Ok(s.clone());
            }
        }
        let (chapter, page) = *self.pages.get(index).ok_or("page out of range")?;
        let chapter = self.chapters.get(chapter as usize).ok_or("chapter out of range")?;
        let scene = Arc::new(build_chapter_page_scene(chapter, page as usize, &self.fonts));
        if let Ok(mut guard) = self.scenes.lock() {
            guard.insert(index, scene.clone());
        }
        Ok(scene)
    }

    /// Reflow the whole book into parallel columns (screen pages) of `col_w`
    /// by `col_h` page units. `columns_per_row` is clamped to `1..=8`; sizes
    /// are clamped to sensible positive ranges. Chapters flow continuously in
    /// reading order; the only break between them is the paragraph boundary.
    ///
    /// The returned layout owns its words and can be shared (it is `Send + Sync`);
    /// column scenes are built lazily and cached by [`FlowLayout::scene`].
    /// The EPUB itself is only read, never mutated.
    #[allow(dead_code)] // public API consumed by the reader's flow mode
    pub fn flow_layout(&self, col_w: f32, col_h: f32, columns_per_row: usize) -> FlowLayout {
        let col_w = clamp_flow_dim(col_w, FLOW_COL_W_RANGE.0, FLOW_COL_W_RANGE.1, FLOW_COL_W_FALLBACK);
        let col_h = clamp_flow_dim(col_h, FLOW_COL_H_RANGE.0, FLOW_COL_H_RANGE.1, FLOW_COL_H_FALLBACK);
        let columns = columns_per_row.clamp(1, FLOW_MAX_COLUMNS);
        let total_source_pages = self.pages.len();
        let last_page = total_source_pages.saturating_sub(1);

        // Global fixed-page index of each chapter's first page.
        let mut chapter_base = vec![usize::MAX; self.chapters.len()];
        for (global, &(ci, _)) in self.pages.iter().enumerate() {
            if let Some(slot) = chapter_base.get_mut(ci as usize) {
                if *slot == usize::MAX {
                    *slot = global;
                }
            }
        }
        for slot in &mut chapter_base {
            if *slot == usize::MAX {
                *slot = last_page;
            }
        }

        let mut builder = FlowBuilder::new(&self.fonts, col_w, col_h, columns);
        let mut item_page: Vec<u32> = Vec::new();
        for (ci, chapter) in self.chapters.iter().enumerate() {
            // Derive item -> original page from the chapter's fixed pages.
            item_page.clear();
            item_page.resize(chapter.items.len(), 0);
            for (page_idx, page) in chapter.pages.iter().enumerate() {
                for &idx in &page.items {
                    if let Some(slot) = item_page.get_mut(idx) {
                        *slot = page_idx as u32;
                    }
                }
            }
            let base = chapter_base.get(ci).copied().unwrap_or(last_page);
            for (idx, item) in chapter.items.iter().enumerate() {
                let within = item_page.get(idx).copied().unwrap_or(0) as usize;
                let source_page = base.saturating_add(within).min(last_page) as u32;
                match item {
                    Item::Line(line) => {
                        if line.words.is_empty() {
                            // Blank placeholder line of an empty chapter.
                            continue;
                        }
                        for word in &line.words {
                            builder.feed_word(word.run, &word.text, word.width, word.cont, word.canon, word.offset, source_page);
                        }
                        // Original wrapped lines were justified (stretch > 0);
                        // the last line of a paragraph (or a <br>/block break)
                        // is not. Re-join the whole paragraph in flow.
                        if line.stretch == 0.0 {
                            builder.finish_paragraph();
                        }
                    }
                    Item::Image(im) => {
                        builder.finish_paragraph();
                        builder.emit_image(&im.pix, source_page, im.canon);
                    }
                }
            }
            builder.finish_paragraph();
        }
        builder.finish(total_source_pages)
    }

    /// Capture a typography-independent semantic anchor for the text or image
    /// at page-space point `(x, y)` on fixed page `page`.
    ///
    /// The point is in fixed page units (typically a viewport centre
    /// transformed into page coordinates). The nearest laid-out line or image
    /// block by vertical position is chosen; gaps and exact ties pick the later
    /// block (the next thing below in reading order). On a text line the
    /// nearest word piece to `x` is chosen; gaps and exact ties pick the word
    /// to the right. Out-of-range pages return `None`. NaN coordinates are
    /// treated as the page origin and finite/infinite coordinates are clamped
    /// to the page box. A page with neither words nor images returns `None`.
    ///
    /// The returned opaque token is `w:<word>:<char_offset>` for text (both
    /// numbers zero-based; `char_offset` is the Unicode scalar offset inside
    /// the canonical source word where the anchored piece starts) or
    /// `i:<image>` for an image occurrence. Both ordinals follow the source
    /// reading order and are independent of font family/size, line spacing,
    /// letter spacing, paragraph spacing, pagination and Flow column width.
    /// Resolve it later with [`Epub::locate_anchor`] (fixed pages) or
    /// [`FlowLayout::locate_anchor`] (Flow columns).
    pub fn anchor_at_point(&self, page: usize, x: f32, y: f32) -> Option<String> {
        let &(chapter_idx, page_idx) = self.pages.get(page)?;
        let chapter = self.chapters.get(chapter_idx as usize)?;
        let spacing = self.fonts.spacing();
        let ls = self.fonts.letter_spacing();
        let x = if x.is_nan() { 0.0 } else { x.clamp(0.0, PAGE_W) };
        let y = if y.is_nan() { 0.0 } else { y.clamp(0.0, PAGE_H) };

        enum Hit<'a> {
            Line(&'a Line),
            Image(&'a ImageItem),
        }
        let mut best: Option<(f32, Hit)> = None;
        for (item, item_y) in page_items(chapter, page_idx as usize, spacing) {
            match item {
                Item::Line(line) => {
                    if line.words.is_empty() {
                        continue;
                    }
                    let top = (item_y + line.baseline - line.size * 0.95).clamp(0.0, PAGE_H);
                    let bottom = (item_y + line.baseline + line.size * 0.25).clamp(0.0, PAGE_H);
                    let dist = if y < top { top - y } else if y > bottom { y - bottom } else { 0.0 };
                    if best.as_ref().map_or(true, |(best_dist, _)| dist <= *best_dist) {
                        best = Some((dist, Hit::Line(line)));
                    }
                }
                Item::Image(im) => {
                    let top = item_y.clamp(0.0, PAGE_H);
                    let bottom = (item_y + im.h).clamp(0.0, PAGE_H);
                    let dist = if y < top { top - y } else if y > bottom { y - bottom } else { 0.0 };
                    if best.as_ref().map_or(true, |(best_dist, _)| dist <= *best_dist) {
                        best = Some((dist, Hit::Image(im)));
                    }
                }
            }
        }

        match best?.1 {
            Hit::Image(im) => Some(image_token(im.canon)),
            Hit::Line(line) => {
                let xs = line_word_xs(line, ls);
                let mut chosen: Option<(usize, f32)> = None;
                for (wi, word) in line.words.iter().enumerate() {
                    let wx = xs[wi];
                    let right = wx + word.width;
                    let dist = if x < wx { wx - x } else if x > right { x - right } else { 0.0 };
                    if chosen.map_or(true, |(_, best_dist)| dist <= best_dist) {
                        chosen = Some((wi, dist));
                    }
                }
                let (wi, _) = chosen?;
                let word = line.words.get(wi)?;
                Some(word_token(word.canon, word.offset))
            }
        }
    }

    /// Convenience for scroll reading positions: capture the first word of
    /// the line nearest to vertical position `y` on `page`. Equivalent to
    /// [`Epub::anchor_at_point`]`(page, MARGIN_X, y)`.
    #[allow(dead_code)]
    pub fn anchor_at_reading_line(&self, page: usize, y: f32) -> Option<String> {
        self.anchor_at_point(page, MARGIN_X, y)
    }

    /// Resolve a canonical anchor token (`w:<word>:<char_offset>` or
    /// `i:<image>`) in this book's fixed-page layout. Returns the current page
    /// and the exact word piece or image box in page units, or `None` for
    /// malformed tokens and tokens that do not belong to this book.
    ///
    /// The lookup uses a lazily built index (once per `Epub`) and never
    /// re-lays out the book. `w:<word>` without an offset means offset `0`;
    /// character offsets beyond the end of the canonical word clamp to its
    /// last laid-out piece. Token parsing is lenient about surrounding
    /// whitespace.
    pub fn locate_anchor(&self, token: &str) -> Option<AnchorLocation> {
        let parsed = parse_anchor_token(token)?;
        let index = self.anchor_index();
        let spacing = self.fonts.spacing();
        let ls = self.fonts.letter_spacing();
        match parsed {
            AnchorToken::Word { word, offset } => {
                let pieces = &index.words;
                let start = pieces.partition_point(|p| p.canon < word);
                if pieces.get(start)?.canon != word {
                    return None;
                }
                let end = start + pieces[start..].partition_point(|p| p.canon == word);
                let within = pieces[start..end].partition_point(|p| p.offset <= offset);
                let piece = pieces[start + within.saturating_sub(1)];
                let &(chapter_idx, page_idx) = self.pages.get(piece.page as usize)?;
                let chapter = self.chapters.get(chapter_idx as usize)?;
                let (item, item_y) = page_item_at(chapter, page_idx as usize, piece.item as usize, spacing)?;
                let Item::Line(line) = item else { return None; };
                let wi = piece.word as usize;
                let anchor_word = line.words.get(wi)?;
                let xs = line_word_xs(line, ls);
                let wx = *xs.get(wi)?;
                let top = (item_y + line.baseline - line.size * 0.95).clamp(0.0, PAGE_H);
                let bottom = (item_y + line.baseline + line.size * 0.25).clamp(0.0, PAGE_H);
                let x0 = wx.clamp(0.0, PAGE_W);
                let x1 = (wx + anchor_word.width).clamp(0.0, PAGE_W).max(x0);
                let rect = [x0, top, x1, bottom.max(top)];
                let line_x0 = xs.first().copied().unwrap_or(wx).clamp(0.0, PAGE_W);
                let line_x1 = (xs.last().copied().unwrap_or(wx)
                    + line.words.last().map(|w| w.width).unwrap_or(0.0))
                    .clamp(0.0, PAGE_W)
                    .max(line_x0);
                let line_rect = [line_x0, top, line_x1, bottom.max(top)];
                Some(AnchorLocation {
                    page: piece.page as usize,
                    source_page: piece.page as usize,
                    rect,
                    line_rect,
                    x: rect[0],
                    y: (top + bottom) * 0.5,
                    baseline: item_y + line.baseline,
                    kind: AnchorKind::Word,
                })
            }
            AnchorToken::Image { image } => {
                let anchor = (*index.images.get(image as usize)?)?;
                let &(chapter_idx, page_idx) = self.pages.get(anchor.page as usize)?;
                let chapter = self.chapters.get(chapter_idx as usize)?;
                let (item, item_y) = page_item_at(chapter, page_idx as usize, anchor.item as usize, spacing)?;
                let Item::Image(im) = item else { return None; };
                let ix = (PAGE_W - im.w) * 0.5;
                let x0 = ix.clamp(0.0, PAGE_W);
                let x1 = (ix + im.w).clamp(0.0, PAGE_W).max(x0);
                let y0 = item_y.clamp(0.0, PAGE_H);
                let y1 = (item_y + im.h).clamp(0.0, PAGE_H).max(y0);
                let rect = [x0, y0, x1, y1];
                Some(AnchorLocation {
                    page: anchor.page as usize,
                    source_page: anchor.page as usize,
                    rect,
                    line_rect: rect,
                    x: x0,
                    y: (y0 + y1) * 0.5,
                    baseline: y1,
                    kind: AnchorKind::Image,
                })
            }
        }
    }

    /// Reading-order index of every laid-out word piece and image occurrence
    /// in the current fixed layout. Built at most once per `Epub`.
    fn anchor_index(&self) -> &AnchorIndex {
        self.anchor_index.get_or_init(|| {
            let mut words: Vec<AnchorPiece> = Vec::new();
            let mut images: Vec<Option<AnchorImage>> = Vec::new();
            for (page, &(chapter_idx, page_idx)) in self.pages.iter().enumerate() {
                let Some(chapter) = self.chapters.get(chapter_idx as usize) else { continue; };
                let Some(chapter_page) = chapter.pages.get(page_idx as usize) else { continue; };
                for &item_idx in &chapter_page.items {
                    let Some(item) = chapter.items.get(item_idx) else { continue; };
                    match item {
                        Item::Line(line) => {
                            for (word_idx, word) in line.words.iter().enumerate() {
                                words.push(AnchorPiece {
                                    canon: word.canon,
                                    offset: word.offset,
                                    page: page as u32,
                                    item: item_idx as u32,
                                    word: word_idx as u32,
                                });
                            }
                        }
                        Item::Image(im) => {
                            let slot = im.canon as usize;
                            if slot >= images.len() {
                                images.resize(slot + 1, None);
                            }
                            images[slot] = Some(AnchorImage { page: page as u32, item: item_idx as u32 });
                        }
                    }
                }
            }
            AnchorIndex { words, images }
        })
    }

    /// Decoded cover image selected from the package metadata (or a sensible
    /// image-chapter fallback), for library thumbnails.
    pub fn cover_pixmap(&self) -> Option<Arc<Pixmap>> {
        self.cover.clone()
    }

    /// Table of contents in document order, with pages mapped into the
    /// current (style-dependent) layout.
    pub fn toc(&self) -> Vec<crate::toc::TocEntry> {
        self.toc_entries.clone()
    }

    /// All non-overlapping case-insensitive occurrences of `query` in page
    /// order. Whitespace in the query is trimmed/collapsed; matches may span
    /// adjacent words and line breaks within a page. Each hit carries the
    /// display-space rectangles of the matched words/lines.
    pub fn search(&self, query: &str) -> Vec<SearchHit> {
        let normalized = collapse_whitespace(query);
        if normalized.is_empty() {
            return Vec::new();
        }
        let needle = normalized.to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let index = self.search_index();
        let mut hits = Vec::new();
        for (page_idx, page) in index.iter().enumerate() {
            let hay = &page.folded;
            if hay.len() < needle.len() {
                continue;
            }
            let mut from = 0usize;
            while from < hay.len() {
                let Some(rel) = hay[from..].find(&needle) else { break; };
                let fs = from + rel;
                let fe = fs + needle.len();
                let (os, oe) = page.orig_range(fs, fe);
                let mut rects = Vec::new();
                let spans = &page.spans;
                let mut k = spans.partition_point(|s| s.end <= os);
                while k < spans.len() && spans[k].start < oe {
                    let r = spans[k].rect;
                    if r[2] > r[0] && r[3] > r[1] {
                        rects.push(r);
                    }
                    k += 1;
                }
                if !rects.is_empty() {
                    let preview = preview_around(&page.text, os, oe.saturating_sub(os), PREVIEW_CHARS);
                    hits.push(SearchHit { page: page_idx, rects, preview });
                }
                from = fe.max(fs + 1);
            }
        }
        hits
    }

    fn search_index(&self) -> &Vec<PageSearch> {
        self.search_cache.get_or_init(|| {
            let mut out = Vec::with_capacity(self.pages.len());
            let spacing = self.fonts.spacing();
            let ls = self.fonts.letter_spacing();
            for &(chapter_idx, page_idx) in &self.pages {
                let Some(chapter) = self.chapters.get(chapter_idx as usize) else {
                    out.push(PageSearch::new(String::new(), Vec::new()));
                    continue;
                };
                let mut text = String::new();
                let mut spans: Vec<Span> = Vec::new();
                for (item, y) in page_items(chapter, page_idx as usize, spacing) {
                    let Item::Line(line) = item else { continue; };
                    let xs = line_word_xs(line, ls);
                    let top = (y + line.baseline - line.size * 0.95).clamp(0.0, PAGE_H);
                    let bottom = (y + line.baseline + line.size * 0.25).clamp(0.0, PAGE_H);
                    for (word, x) in line.words.iter().zip(xs) {
                        if word.text.is_empty() {
                            continue;
                        }
                        if !spans.is_empty() {
                            text.push(' ');
                        }
                        let start = text.len();
                        text.push_str(&word.text);
                        let end = text.len();
                        let x0 = x.clamp(0.0, PAGE_W);
                        let x1 = (x + word.width).clamp(0.0, PAGE_W);
                        spans.push(Span { start, end, rect: [x0, top, x1.max(x0), bottom.max(top)] });
                    }
                }
                out.push(PageSearch::new(text, spans));
            }
            out
        })
    }
}

// ---------------------------------------------------------------------------
// Canonical semantic anchors
// ---------------------------------------------------------------------------

/// Parsed form of an opaque canonical anchor token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnchorToken {
    /// `w:<word>:<char_offset>` (or `w:<word>` for offset 0).
    Word { word: u32, offset: u32 },
    /// `i:<image>`.
    Image { image: u32 },
}

/// Parse an anchor token. Returns `None` for anything malformed. Offsets are
/// Unicode scalar (char) offsets into the canonical source word.
fn parse_anchor_token(token: &str) -> Option<AnchorToken> {
    let token = token.trim();
    if let Some(rest) = token.strip_prefix("w:") {
        let mut parts = rest.split(':');
        let word: u32 = parts.next()?.parse().ok()?;
        let offset: u32 = match parts.next() {
            Some(raw) => raw.parse().ok()?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(AnchorToken::Word { word, offset })
    } else if let Some(rest) = token.strip_prefix("i:") {
        if rest.contains(':') {
            return None;
        }
        Some(AnchorToken::Image { image: rest.parse().ok()? })
    } else {
        None
    }
}

fn word_token(word: u32, offset: u32) -> String {
    format!("w:{word}:{offset}")
}

fn image_token(image: u32) -> String {
    format!("i:{image}")
}

/// One laid-out word piece in fixed reading order. A canonical source word
/// that was split by character still has a single `canon` ordinal; each piece
/// records its starting character `offset` inside that word.
#[derive(Clone, Copy)]
struct AnchorPiece {
    canon: u32,
    offset: u32,
    page: u32,
    item: u32,
    word: u32,
}

/// Fixed-layout position of one image occurrence.
#[derive(Clone, Copy)]
struct AnchorImage {
    page: u32,
    item: u32,
}

/// Lazy fixed-layout anchor index. `words` is sorted by `(canon, offset)`
/// because both follow reading order; `images` is indexed by canonical image
/// ordinal.
struct AnchorIndex {
    words: Vec<AnchorPiece>,
    images: Vec<Option<AnchorImage>>,
}

/// Assign typography-independent canonical ordinals to source word chunks and
/// image occurrences in book reading order.
///
/// `layout_chapter` may split one source word into several fixed-page `Word`
/// pieces when it is wider than the text column; pieces after the first have
/// `cont == true` and therefore inherit the same canonical ordinal with
/// cumulative character offsets. The number and order of source word chunks
/// and image items do not depend on any [`EpubStyle`] field, so these ordinals
/// are identical under every typography.
fn assign_canonical_anchors(chapters: &mut [Chapter]) {
    let mut next_word = 0u32;
    let mut next_image = 0u32;
    for chapter in chapters.iter_mut() {
        let mut current: Option<u32> = None;
        let mut offset = 0u32;
        for item in chapter.items.iter_mut() {
            match item {
                Item::Line(line) => {
                    for word in line.words.iter_mut() {
                        if !word.cont || current.is_none() {
                            current = Some(next_word);
                            next_word = next_word.saturating_add(1);
                            offset = 0;
                        }
                        word.canon = current.unwrap_or(0);
                        word.offset = offset;
                        offset = offset.saturating_add(word.text.chars().count() as u32);
                    }
                }
                Item::Image(im) => {
                    im.canon = next_image;
                    next_image = next_image.saturating_add(1);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Layout data and font metrics
// ---------------------------------------------------------------------------

/// Fonts plus the validated style values used consistently by layout, scene
/// drawing and the search index.
#[derive(Clone)]
struct Fonts {
    style: EpubStyle,
    upem: [f32; 4],
}

impl Fonts {
    fn new(style: &EpubStyle) -> Self {
        let upem_of = |f: &ab_glyph::FontArc| f.units_per_em().filter(|u| u.is_finite() && *u > 0.0).unwrap_or(1000.0);
        Self {
            upem: [upem_of(&style.body), upem_of(&style.bold), upem_of(&style.italic), upem_of(&style.bold_italic)],
            style: style.clone(),
        }
    }

    fn face(&self, bold: bool, italic: bool) -> (&ab_glyph::FontArc, f32) {
        match (bold, italic) {
            (true, true) => (&self.style.bold_italic, self.upem[3]),
            (true, false) => (&self.style.bold, self.upem[1]),
            (false, true) => (&self.style.italic, self.upem[2]),
            (false, false) => (&self.style.body, self.upem[0]),
        }
    }

    fn font_size(&self) -> f32 {
        if self.style.font_size.is_finite() { self.style.font_size.max(1.0) } else { BODY_SIZE }
    }

    fn line_spacing(&self) -> f32 {
        if self.style.line_spacing.is_finite() { self.style.line_spacing.max(0.2) } else { DEFAULT_LINE_SPACING }
    }

    fn spacing(&self) -> f32 {
        if self.style.paragraph_spacing.is_finite() { self.style.paragraph_spacing.max(0.0) } else { DEFAULT_PARAGRAPH_SPACING }
    }

    fn letter_spacing(&self) -> f32 {
        if self.style.letter_spacing.is_finite() { self.style.letter_spacing } else { 0.0 }
    }

    fn image_gap(&self) -> f32 {
        self.font_size() * IMAGE_GAP_FACTOR
    }

    fn char_advance(&self, run: &Run, c: char) -> f32 {
        let (face, upem) = self.face(run.bold, run.italic);
        face.h_advance_unscaled(face.glyph_id(c)) / upem * run.size
    }

    /// Width of one word including the letter spacing between its glyphs.
    fn word_width(&self, run: &Run, text: &str) -> f32 {
        let (face, upem) = self.face(run.bold, run.italic);
        let mut total = 0.0f32;
        let mut count = 0usize;
        for c in text.chars() {
            total += face.h_advance_unscaled(face.glyph_id(c)) / upem * run.size;
            count += 1;
        }
        if count > 1 {
            total += self.letter_spacing() * (count - 1) as f32;
        }
        total
    }

    /// Gap between two adjacent words; `next_size` is the following word's
    /// font size (also the historical behaviour).
    fn space_gap(&self, next_size: f32) -> f32 {
        next_size * SPACE_EM + self.letter_spacing()
    }
}

#[derive(Clone, Copy)]
struct Run {
    size: f32,
    bold: bool,
    italic: bool,
}

struct Word {
    run: Run,
    text: String,
    width: f32,
    /// True when this piece continues the previous word: long words are split
    /// by characters while laying out the fixed page, and flow layout joins
    /// those pieces with letter spacing instead of a word gap.
    cont: bool,
    /// Canonical source reading-order word ordinal (typography-independent).
    canon: u32,
    /// Character offset inside the canonical word where this piece starts.
    offset: u32,
}

struct Line {
    words: Vec<Word>,
    /// Distance to the next line slot (font size * line spacing).
    height: f32,
    baseline: f32,
    size: f32,
    /// Extra advance distributed over every inter-word gap in this line.
    stretch: f32,
}

struct ImageItem {
    pix: Arc<Pixmap>,
    w: f32,
    h: f32,
    /// Cover or standalone image page: centred on the whole page.
    solo: bool,
    /// Zip entry index of the decoded asset.
    entry: usize,
    /// Canonical source reading-order image ordinal (typography-independent).
    canon: u32,
}

enum Item {
    Line(Line),
    Image(ImageItem),
}

struct ChapterPage {
    items: Vec<usize>,
}

struct Chapter {
    #[allow(dead_code)]
    name: String,
    items: Vec<Item>,
    pages: Vec<ChapterPage>,
    is_cover: bool,
}

// ---------------------------------------------------------------------------
// Chapter layout
// ---------------------------------------------------------------------------

fn push_line(items: &mut Vec<Item>, words: Vec<Word>, size: f32, justify: bool, max_w: f32, fonts: &Fonts) {
    if words.is_empty() {
        return;
    }
    let size = size.max(1.0);
    let height = size * fonts.line_spacing();
    let baseline = height * BASELINE_RATIO;
    let gaps = words.len().saturating_sub(1);
    let mut natural = 0.0f32;
    for (i, word) in words.iter().enumerate() {
        natural += word.width;
        if i + 1 < words.len() {
            natural += fonts.space_gap(words[i + 1].run.size);
        }
    }
    let stretch = if justify && gaps > 0 { ((max_w - natural).max(0.0)) / gaps as f32 } else { 0.0 };
    items.push(Item::Line(Line { words, height, baseline, size, stretch }));
}

/// Break the pending words into lines and append them to `items`.
fn flush_words(words: &mut Vec<Word>, items: &mut Vec<Item>, max_w: f32, fonts: &Fonts) {
    if words.is_empty() {
        return;
    }
    let mut line_words: Vec<Word> = Vec::new();
    let mut line_w = 0.0f32;
    let mut line_size = 0.0f32;
    for word in words.drain(..) {
        if line_words.is_empty() {
            line_w = word.width;
            line_size = word.run.size;
            line_words.push(word);
            continue;
        }
        let gap = fonts.space_gap(word.run.size);
        if line_w + gap + word.width > max_w {
            let size = line_size.max(1.0);
            push_line(items, std::mem::take(&mut line_words), size, true, max_w, fonts);
            line_w = word.width;
            line_size = word.run.size;
        } else {
            line_w += gap + word.width;
            line_size = line_size.max(word.run.size);
        }
        line_words.push(word);
    }
    if !line_words.is_empty() {
        let size = line_size.max(1.0);
        push_line(items, line_words, size, false, max_w, fonts);
    }
}

fn is_skip_tag(name: &str) -> bool {
    matches!(name, "script" | "style" | "head" | "title" | "meta" | "link")
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "section"
            | "article"
            | "blockquote"
            | "ul"
            | "ol"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "figure"
            | "figcaption"
            | "pre"
            | "li"
            | "tr"
            | "dd"
            | "dt"
            | "hr"
            | "svg"
            | "header"
            | "footer"
            | "aside"
            | "main"
            | "nav"
    )
}

/// Parse a numeric image dimension (`width`/`height` attribute). Percentages
/// and other relative units are ignored (return `None`).
fn attr_length(attrs: &[(String, String)], name: &str) -> Option<f32> {
    let raw = attr_local(attrs, name)?.trim().to_ascii_lowercase();
    let num = raw.strip_suffix("px").unwrap_or(&raw).trim();
    let value: f32 = num.parse().ok()?;
    (value.is_finite() && value > 0.0).then_some(value)
}

/// Size of an image that sits in the text flow: centred, aspect-preserving,
/// never wider than the text column, never taller than the page allows.
/// Decorative images stay at natural size; real illustrations may grow by at
/// most [`MAX_ILLUSTRATION_UPSCALE`]; explicit width/height attributes act as
/// a size hint (bounded by the same limits).
fn in_flow_image_size(pix: &Pixmap, attrs: &[(String, String)], max_w: f32, avail_h: f32) -> (f32, f32) {
    let nw = pix.w.max(1) as f32;
    let nh = pix.h.max(1) as f32;
    let decorative = nw.max(nh) <= DECORATIVE_MAX_PX;
    let max_scale = if decorative { 1.0 } else { MAX_ILLUSTRATION_UPSCALE };
    let hint = match (attr_length(attrs, "width"), attr_length(attrs, "height")) {
        (Some(w), Some(h)) => Some((w / nw).min(h / nh)),
        (Some(w), None) => Some(w / nw),
        (None, Some(h)) => Some(h / nh),
        (None, None) => None,
    };
    let fit = (max_w / nw).min(avail_h / nh);
    let scale = hint.unwrap_or(max_scale).min(max_scale).min(fit).max(0.001);
    (nw * scale, nh * scale)
}

fn image_for(zip: &Archive, cache: &mut HashMap<usize, Option<Arc<Pixmap>>>, entry: usize) -> Option<Arc<Pixmap>> {
    if let Some(hit) = cache.get(&entry) {
        return hit.clone();
    }
    let decoded = zip.read(entry).ok().and_then(|bytes| crate::decode::decode_bytes(&bytes).ok()).map(Arc::new);
    cache.insert(entry, decoded.clone());
    decoded
}

fn raster_image_chapter(zip: &Archive, images: &mut HashMap<usize, Option<Arc<Pixmap>>>, entry_idx: usize, is_cover: bool) -> Option<Chapter> {
    let pix = image_for(zip, images, entry_idx)?;
    let name = zip.entries.get(entry_idx).map(|e| e.name.clone()).unwrap_or_default();
    let nw = pix.w.max(1) as f32;
    let nh = pix.h.max(1) as f32;
    let pad = if is_cover { 0.0 } else { SOLO_PAD };
    let scale = ((PAGE_W - 2.0 * pad) / nw).min((PAGE_H - 2.0 * pad) / nh);
    let im = ImageItem { pix, w: nw * scale, h: nh * scale, solo: true, entry: entry_idx, canon: 0 };
    Some(Chapter { name, items: vec![Item::Image(im)], pages: vec![ChapterPage { items: vec![0] }], is_cover })
}

#[allow(clippy::too_many_arguments)]
fn layout_chapter(
    data: &[u8],
    base: &str,
    zip: &Archive,
    index: &ZipIndex,
    fonts: &Fonts,
    images: &mut HashMap<usize, Option<Arc<Pixmap>>>,
    is_cover_page: bool,
    cover_image: Option<usize>,
) -> Chapter {
    let mut tokenizer = Tokenizer::new(data);
    let mut items: Vec<Item> = Vec::new();
    let mut words: Vec<Word> = Vec::new();
    let body_size = fonts.font_size();
    let spacing = fonts.spacing();
    let ls = fonts.letter_spacing();
    let mut run = Run { size: body_size, bold: false, italic: false };
    let mut bold_depth = 0i32;
    let mut italic_depth = 0i32;
    let mut heading: Option<f32> = None;

    let max_w = PAGE_W - 2.0 * MARGIN_X;
    let image_gap = fonts.image_gap();
    let usable = PAGE_H - MARGIN_TOP - MARGIN_BOTTOM;
    let avail_h = (usable - spacing - image_gap).max(1.0);

    while let Some(tok) = tokenizer.next() {
        match tok {
            Tok::Text(text) => {
                for chunk in text.split_inclusive(|c: char| c.is_whitespace()) {
                    let word_text: String = chunk
                        .trim_end_matches(|c: char| c.is_whitespace())
                        .chars()
                        .filter(|c| !c.is_control() && !matches!(c, '\u{feff}' | '\u{200b}' | '\u{00ad}'))
                        .collect();
                    if word_text.is_empty() {
                        continue;
                    }
                    let mut word_run = run;
                    if let Some(size) = heading {
                        word_run.size = size;
                        word_run.bold = true;
                    }
                    let width = fonts.word_width(&word_run, &word_text);
                    if width > max_w {
                        // Break words that cannot fit on a line by themselves.
                        let mut piece = String::new();
                        let mut piece_w = 0.0f32;
                        let mut piece_chars = 0usize;
                        let mut piece_cont = false;
                        for c in word_text.chars() {
                            let cw = fonts.char_advance(&word_run, c);
                            let next_w = if piece_chars == 0 { cw } else { piece_w + ls + cw };
                            if piece_chars > 0 && next_w > max_w {
                                words.push(Word { run: word_run, text: std::mem::take(&mut piece), width: piece_w, cont: piece_cont, canon: 0, offset: 0 });
                                piece_chars = 0;
                                piece_w = cw;
                                piece_cont = true;
                            } else {
                                piece_w = next_w;
                            }
                            piece.push(c);
                            piece_chars += 1;
                        }
                        if !piece.is_empty() {
                            words.push(Word { run: word_run, text: piece, width: piece_w, cont: piece_cont, canon: 0, offset: 0 });
                        }
                    } else {
                        words.push(Word { run: word_run, text: word_text, width, cont: false, canon: 0, offset: 0 });
                    }
                }
            }
            Tok::Start { name, attrs, .. } => {
                if is_skip_tag(&name) {
                    continue;
                }
                match name.as_str() {
                    "b" | "strong" => {
                        bold_depth += 1;
                        run.bold = true;
                    }
                    "i" | "em" | "cite" => {
                        italic_depth += 1;
                        run.italic = true;
                    }
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        flush_words(&mut words, &mut items, max_w, fonts);
                        let scale = body_size / BODY_SIZE;
                        let size = match name.as_str() {
                            "h1" => 52.0,
                            "h2" => 44.0,
                            "h3" => 38.0,
                            _ => 34.0,
                        };
                        heading = Some(size * scale);
                    }
                    "br" => {
                        flush_words(&mut words, &mut items, max_w, fonts);
                    }
                    "img" | "image" => {
                        let src = attr_local(&attrs, "src").or_else(|| attr_local(&attrs, "href"));
                        if let Some(src) = src {
                            let path = resolve_href(base, src);
                            if let Some(entry_idx) = index.find(&path) {
                                if let Some(pix) = image_for(zip, images, entry_idx) {
                                    flush_words(&mut words, &mut items, max_w, fonts);
                                    let (w, h) = in_flow_image_size(&pix, &attrs, max_w, avail_h);
                                    items.push(Item::Image(ImageItem { pix, w, h, solo: false, entry: entry_idx, canon: 0 }));
                                }
                            }
                        }
                    }
                    other if is_block_tag(other) => {
                        flush_words(&mut words, &mut items, max_w, fonts);
                    }
                    _ => {}
                }
            }
            Tok::End(name) => match name.as_str() {
                "b" | "strong" => {
                    bold_depth = (bold_depth - 1).max(0);
                    run.bold = bold_depth > 0;
                }
                "i" | "em" | "cite" => {
                    italic_depth = (italic_depth - 1).max(0);
                    run.italic = italic_depth > 0;
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    flush_words(&mut words, &mut items, max_w, fonts);
                    heading = None;
                }
                other if is_block_tag(other) => {
                    flush_words(&mut words, &mut items, max_w, fonts);
                }
                _ => {}
            },
        }
    }
    flush_words(&mut words, &mut items, max_w, fonts);

    // A chapter that contains nothing but a single image is a cover or a
    // standalone illustration page: let it fill the page, centred and
    // aspect-correct. Cover pages use the full page; other plates keep a
    // small breathing margin.
    let mut is_cover = is_cover_page;
    if items.len() == 1 {
        if let Item::Image(im) = &mut items[0] {
            let cover_img = is_cover_page || cover_image == Some(im.entry);
            let pad = if cover_img { 0.0 } else { SOLO_PAD };
            let nw = im.pix.w.max(1) as f32;
            let nh = im.pix.h.max(1) as f32;
            let scale = ((PAGE_W - 2.0 * pad) / nw).min((PAGE_H - 2.0 * pad) / nh);
            im.w = nw * scale;
            im.h = nh * scale;
            im.solo = true;
            if cover_img {
                is_cover = true;
            }
        }
    }
    if is_cover_page && items.iter().any(|it| matches!(it, Item::Image(_))) {
        is_cover = true;
    }

    if items.is_empty() {
        // Empty (or image-less) chapter: keep a blank page so the spine order
        // and page numbering stay stable.
        let size = body_size;
        let height = size * fonts.line_spacing();
        items.push(Item::Line(Line { words: Vec::new(), height, baseline: height * BASELINE_RATIO, size, stretch: 0.0 }));
    }

    // Paginate using the exact slot heights the scene/search builders use.
    let mut pages: Vec<ChapterPage> = Vec::new();
    let mut current = ChapterPage { items: Vec::new() };
    let mut y = 0.0f32;
    for (idx, item) in items.iter().enumerate() {
        let slot = match item {
            Item::Line(line) => line.height + spacing,
            Item::Image(im) => {
                if im.solo {
                    0.0
                } else {
                    im.h + image_gap + spacing
                }
            }
        };
        if !current.items.is_empty() && y + slot > usable + 0.001 {
            pages.push(std::mem::replace(&mut current, ChapterPage { items: Vec::new() }));
            y = 0.0;
        }
        current.items.push(idx);
        y += slot;
    }
    if !current.items.is_empty() {
        pages.push(current);
    }
    if pages.is_empty() {
        pages.push(ChapterPage { items: Vec::new() });
    }
    Chapter { name: base.to_string(), items, pages, is_cover }
}

// ---------------------------------------------------------------------------
// Scene building (shared geometry with the search index)
// ---------------------------------------------------------------------------

/// Items of a chapter page paired with their top y coordinate. Solo images
/// are vertically centred on the page; the rest start at the top margin.
fn page_items(chapter: &Chapter, page: usize, spacing: f32) -> Vec<(&Item, f32)> {
    let mut out = Vec::new();
    let Some(pg) = chapter.pages.get(page) else { return out; };
    let mut y = MARGIN_TOP;
    for &idx in &pg.items {
        let Some(item) = chapter.items.get(idx) else { continue; };
        match item {
            Item::Line(line) => {
                out.push((item, y));
                y += line.height + spacing;
            }
            Item::Image(im) => {
                if im.solo {
                    out.push((item, ((PAGE_H - im.h) * 0.5).max(0.0)));
                } else {
                    out.push((item, y));
                    y += im.h + spacing;
                }
            }
        }
    }
    out
}

/// Locate one chapter item (by index in `chapter.items`) together with the
/// same page-space top `y` that [`page_items`] gives it for rendering. Used by
/// anchor lookup so returned boxes match scene geometry exactly.
fn page_item_at(chapter: &Chapter, page: usize, target: usize, spacing: f32) -> Option<(&Item, f32)> {
    let pg = chapter.pages.get(page)?;
    let mut y = MARGIN_TOP;
    for &idx in &pg.items {
        let item = chapter.items.get(idx)?;
        match item {
            Item::Line(line) => {
                if idx == target {
                    return Some((item, y));
                }
                y += line.height + spacing;
            }
            Item::Image(im) => {
                if im.solo {
                    if idx == target {
                        return Some((item, ((PAGE_H - im.h) * 0.5).max(0.0)));
                    }
                } else {
                    if idx == target {
                        return Some((item, y));
                    }
                    y += im.h + spacing;
                }
            }
        }
    }
    None
}

/// Starting x of every word on a line, including justification stretch and
/// letter spacing. Both the scene builder and the search index use this.
fn line_word_xs(line: &Line, letter_spacing: f32) -> Vec<f32> {
    let mut xs = Vec::with_capacity(line.words.len());
    let mut x = MARGIN_X;
    for (i, word) in line.words.iter().enumerate() {
        xs.push(x);
        if let Some(next) = line.words.get(i + 1) {
            x += word.width + next.run.size * SPACE_EM + letter_spacing + line.stretch;
        }
    }
    xs
}

fn build_chapter_page_scene(chapter: &Chapter, page: usize, fonts: &Fonts) -> Scene {
    let mut scene = Scene { draws: Vec::new(), images: Vec::new() };
    let spacing = fonts.spacing();
    let ls = fonts.letter_spacing();
    let paint: [u8; 4] = [24, 22, 20, 255];
    for (item, y) in page_items(chapter, page, spacing) {
        match item {
            Item::Line(line) => {
                let xs = line_word_xs(line, ls);
                let baseline = y + line.baseline;
                for (word, wx) in line.words.iter().zip(xs) {
                    let (face, upem) = fonts.face(word.run.bold, word.run.italic);
                    let scale = word.run.size / upem.max(1.0);
                    let mut offset = 0.0f32;
                    let count = word.text.chars().count();
                    for (ci, c) in word.text.chars().enumerate() {
                        let gid = face.glyph_id(c);
                        let m = Affine::translate(wx + offset, baseline).mul(Affine::scale(scale, -scale));
                        if let Some(path) = glyph_path(face, gid, &m) {
                            let bounds = path.bounds();
                            if !bounds.is_empty() {
                                scene.draws.push(Draw::Fill {
                                    path: Arc::new(path),
                                    color: paint,
                                    alpha: 1.0,
                                    clip: Rect::new(0.0, 0.0, PAGE_W, PAGE_H),
                                    bounds,
                                });
                            }
                        }
                        offset += face.h_advance_unscaled(gid) / upem.max(1.0) * word.run.size;
                        if ci + 1 < count {
                            offset += ls;
                        }
                    }
                }
            }
            Item::Image(im) => {
                let x = (PAGE_W - im.w) * 0.5;
                let idx = scene.images.len() as u32;
                scene.images.push(Arc::new(SceneImage { pix: im.pix.clone(), alpha: 1.0, mask: None }));
                let unit = Affine::translate(x, y).mul(Affine::scale(im.w, im.h));
                scene.draws.push(Draw::Image {
                    index: idx,
                    unit,
                    alpha: 1.0,
                    clip: Rect::new(0.0, 0.0, PAGE_W, PAGE_H),
                    bounds: Rect::new(x, y, x + im.w, y + im.h),
                });
            }
        }
    }
    scene
}

fn glyph_path(face: &ab_glyph::FontArc, gid: ab_glyph::GlyphId, m: &Affine) -> Option<Path> {
    let outline = face.outline(gid)?;
    if outline.curves.is_empty() {
        return None;
    }
    let mut path = Path::default();
    let tp = |p: ab_glyph::Point| m.apply(Pt::new(p.x, p.y));
    let mut cur: Option<Pt> = None;
    for curve in &outline.curves {
        match *curve {
            ab_glyph::OutlineCurve::Line(a, b) => {
                let pa = tp(a);
                if cur.map(|c| (c.x - pa.x).abs() > 1e-4 || (c.y - pa.y).abs() > 1e-4).unwrap_or(true) {
                    path.move_to(pa.x, pa.y);
                }
                let pb = tp(b);
                path.line_to(pb.x, pb.y);
                cur = Some(pb);
            }
            ab_glyph::OutlineCurve::Quad(a, c, b) => {
                let pa = tp(a);
                if cur.map(|p| (p.x - pa.x).abs() > 1e-4 || (p.y - pa.y).abs() > 1e-4).unwrap_or(true) {
                    path.move_to(pa.x, pa.y);
                }
                let pc = tp(c);
                let pb = tp(b);
                path.quad_to(pc.x, pc.y, pb.x, pb.y);
                cur = Some(pb);
            }
            ab_glyph::OutlineCurve::Cubic(a, c1, c2, b) => {
                let pa = tp(a);
                if cur.map(|p| (p.x - pa.x).abs() > 1e-4 || (p.y - pa.y).abs() > 1e-4).unwrap_or(true) {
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

// ---------------------------------------------------------------------------
// Whole-book reflow ("flow") layout
// ---------------------------------------------------------------------------

/// High bit set in virtual page indices used for flow columns.
#[allow(dead_code)]
pub const FLOW_PAGE_BIT: u32 = 0x8000_0000;

#[allow(dead_code)]
const FLOW_COL_W_RANGE: (f32, f32) = (80.0, 12_000.0);
#[allow(dead_code)]
const FLOW_COL_H_RANGE: (f32, f32) = (100.0, 40_000.0);
#[allow(dead_code)]
const FLOW_COL_W_FALLBACK: f32 = 560.0;
#[allow(dead_code)]
const FLOW_COL_H_FALLBACK: f32 = 900.0;
#[allow(dead_code)]
const FLOW_MAX_COLUMNS: usize = 8;
/// Slack (page units) allowed when deciding that a word just fits a line.
#[allow(dead_code)]
const FLOW_FIT_EPS: f32 = 1e-3;
/// Soft limit on lazily built column scenes kept per layout.
#[allow(dead_code)]
const FLOW_SCENE_CACHE_MAX: usize = 128;
/// Near-black ink so the renderer maps it to the theme colour, like fixed pages.
#[allow(dead_code)]
const FLOW_PAINT: [u8; 4] = [24, 22, 20, 255];

/// Position and size of one line or image block inside a flow column.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlowPos {
    /// Zero-based flow column (virtual page).
    pub column: usize,
    /// Top of the line/image block inside that column, in column units.
    pub y: f32,
    /// Height of that line/image block in column units.
    pub height: f32,
    /// Global word ordinal: first word on the line, or the next word for an image block.
    pub word: u32,
    /// Zero-based original fixed page index this block came from.
    pub source_page: usize,
}

/// Word and source-page range covered by one flow column.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlowColumnInfo {
    /// First original fixed page contributing a block to this column.
    pub first_source_page: usize,
    /// Last original fixed page contributing a block to this column.
    pub last_source_page: usize,
    /// First word ordinal in this column (inclusive).
    pub start_word: u32,
    /// One past the last word ordinal in this column (exclusive).
    pub end_word: u32,
}

/// Font-metric-width of a word inside a flow column. Character-split pieces of
/// one long word keep adjacent ordinals and are flagged with `cont`.
#[allow(dead_code)]
struct FlowWord {
    run: Run,
    text: Box<str>,
    width: f32,
    /// Continues the previous word: join with letter spacing, not a word gap.
    cont: bool,
    source_page: u32,
    /// Canonical source word ordinal this flow fragment belongs to.
    canon: u32,
    /// Character offset of this fragment inside the canonical source word.
    offset: u32,
}

#[allow(dead_code)]
struct FlowLine {
    words: Vec<FlowWord>,
    baseline: f32,
}

#[allow(dead_code)]
struct FlowImage {
    pix: Arc<Pixmap>,
    x: f32,
    w: f32,
    h: f32,
    /// Canonical source reading-order image ordinal.
    canon: u32,
}

#[allow(dead_code)]
enum FlowBlockKind {
    Line(FlowLine),
    Image(FlowImage),
}

/// One laid-out line or inline image inside a column.
#[allow(dead_code)]
struct FlowBlock {
    y: f32,
    height: f32,
    /// First global word ordinal on a line; the next word ordinal for an image.
    word: u32,
    /// One past the last word ordinal on a line; equal to `word` for an image.
    word_end: u32,
    source_page: u32,
    kind: FlowBlockKind,
}

#[allow(dead_code)]
impl FlowBlock {
    fn pos(&self, column: usize) -> FlowPos {
        FlowPos {
            column,
            y: self.y,
            height: self.height,
            word: self.word,
            source_page: self.source_page as usize,
        }
    }
}

#[allow(dead_code)]
struct FlowColumn {
    blocks: Vec<FlowBlock>,
    info: FlowColumnInfo,
}

#[allow(dead_code)]
impl FlowColumn {
    fn empty() -> Self {
        Self {
            blocks: Vec::new(),
            info: FlowColumnInfo { first_source_page: 0, last_source_page: 0, start_word: 0, end_word: 0 },
        }
    }
}

/// Binary-search key for `locate_word`: one per text line, in reading order.
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct FlowLineLoc {
    column: u32,
    block: u32,
    /// Exclusive end of the line's word range; strictly increasing.
    word_end: u32,
}

/// Binary-search key for canonical word anchors: one per flow word fragment,
/// in flow reading order. `(canon, offset)` is strictly increasing.
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct FlowWordLoc {
    canon: u32,
    offset: u32,
    column: usize,
    block: usize,
}

/// Column/block position of one flow image block.
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct FlowBlockRef {
    column: usize,
    block: usize,
}

/// Whole-book reflow result: the book flattened into parallel columns of
/// `col_w` by `col_h` page units. Cheap to share behind an `Arc`; column
/// scenes are built on first use and cached.
#[allow(dead_code)]
pub struct FlowLayout {
    /// Column content width in page units (clamped to `80..=12000`).
    pub col_w: f32,
    /// Column content height in page units (clamped to `100..=40000`).
    pub col_h: f32,
    /// Columns per row (clamped to `1..=8`).
    pub columns: usize,
    /// Total flow columns (virtual pages); always at least 1.
    pub column_count: usize,
    /// `ceil(column_count / columns)`, at least 1.
    pub rows: usize,
    /// Total global word (or character-split word fragment) count.
    pub total_words: u32,
    /// Original fixed-page count.
    pub total_source_pages: usize,
    fonts: Fonts,
    flow_columns: Vec<FlowColumn>,
    line_locs: Vec<FlowLineLoc>,
    /// Canonical word fragment lookup in flow reading order.
    word_locs: Vec<FlowWordLoc>,
    /// Column/block of every canonical image ordinal, indexed by ordinal.
    image_locs: Vec<Option<FlowBlockRef>>,
    scenes: Mutex<HashMap<usize, Arc<Scene>>>,
}

#[allow(dead_code)]
impl FlowLayout {
    /// Build (and cache) the vector scene for one flow column, in local column
    /// coordinates `(0..col_w, 0..col_h)`. Text is drawn with the fixed pages'
    /// near-black fill so the renderer maps it to the theme ink; images use
    /// `Draw::Image`; every draw is clipped to `(0, 0, col_w, col_h)`.
    /// An out-of-range column yields an empty scene.
    pub fn scene(&self, column: usize) -> Arc<Scene> {
        if let Ok(guard) = self.scenes.lock() {
            if let Some(scene) = guard.get(&column) {
                return scene.clone();
            }
        }
        let scene = Arc::new(self.build_column_scene(column));
        if let Ok(mut guard) = self.scenes.lock() {
            if guard.len() >= FLOW_SCENE_CACHE_MAX {
                guard.clear();
            }
            guard.insert(column, scene.clone());
        }
        scene
    }

    fn build_column_scene(&self, column: usize) -> Scene {
        let mut scene = Scene { draws: Vec::new(), images: Vec::new() };
        let Some(col) = self.flow_columns.get(column) else { return scene; };
        let clip = Rect::new(0.0, 0.0, self.col_w, self.col_h);
        let ls = self.fonts.letter_spacing();
        for block in &col.blocks {
            match &block.kind {
                FlowBlockKind::Line(line) => {
                    let baseline = block.y + line.baseline;
                    let mut wx = 0.0f32;
                    for (i, word) in line.words.iter().enumerate() {
                        let (face, upem) = self.fonts.face(word.run.bold, word.run.italic);
                        let upem = upem.max(1.0);
                        let scale = word.run.size / upem;
                        let mut offset = 0.0f32;
                        let count = word.text.chars().count();
                        for (ci, c) in word.text.chars().enumerate() {
                            let gid = face.glyph_id(c);
                            let m = Affine::translate(wx + offset, baseline).mul(Affine::scale(scale, -scale));
                            if let Some(path) = glyph_path(face, gid, &m) {
                                let bounds = path.bounds();
                                if !bounds.is_empty() {
                                    scene.draws.push(Draw::Fill {
                                        path: Arc::new(path),
                                        color: FLOW_PAINT,
                                        alpha: 1.0,
                                        clip,
                                        bounds,
                                    });
                                }
                            }
                            offset += face.h_advance_unscaled(gid) / upem * word.run.size;
                            if ci + 1 < count {
                                offset += ls;
                            }
                        }
                        if let Some(next) = line.words.get(i + 1) {
                            wx += word.width + if next.cont { ls } else { next.run.size * SPACE_EM + ls };
                        }
                    }
                }
                FlowBlockKind::Image(im) => {
                    let idx = scene.images.len() as u32;
                    scene.images.push(Arc::new(SceneImage { pix: im.pix.clone(), alpha: 1.0, mask: None }));
                    let unit = Affine::translate(im.x, block.y).mul(Affine::scale(im.w, im.h));
                    scene.draws.push(Draw::Image {
                        index: idx,
                        unit,
                        alpha: 1.0,
                        clip,
                        bounds: Rect::new(im.x, block.y, im.x + im.w, block.y + im.h),
                    });
                }
            }
        }
        scene
    }

    /// `(column, block index)` selected for a reading position, shared by
    /// [`FlowLayout::anchor_at`] and [`FlowLayout::token_at`].
    fn anchor_block_at(&self, column: usize, y_units: f32) -> Option<(usize, usize)> {
        if column >= self.flow_columns.len() {
            return None;
        }
        let mut target_col = column;
        if self.flow_columns[target_col].blocks.is_empty() {
            target_col = (0..target_col).rev().find(|&ci| !self.flow_columns[ci].blocks.is_empty())?;
            return Some((target_col, 0));
        }
        // NaN and negative offsets behave like the top of the column.
        let y = if y_units.is_nan() || y_units < 0.0 { 0.0 } else { y_units };
        let blocks = &self.flow_columns[target_col].blocks;
        // Blocks are ordered top-to-bottom and never overlap: the first one
        // whose bottom lies below `y` is the block intersecting `y` or the
        // next one down when `y` is in a gap.
        let idx = blocks.partition_point(|b| b.y + b.height <= y);
        Some((target_col, idx.min(blocks.len() - 1)))
    }

    /// First line/image block intersecting vertical position `y_units` in a
    /// column (typically the viewport top). If `y_units` falls in a gap the
    /// next block at/below it is chosen; if none remain, the last block of the
    /// column is chosen. An empty column falls back to the nearest previous
    /// non-empty column. Out-of-range columns and fully blank flows return `None`.
    pub fn anchor_at(&self, column: usize, y_units: f32) -> Option<FlowPos> {
        let (ci, bi) = self.anchor_block_at(column, y_units)?;
        let block = self.flow_columns.get(ci)?.blocks.get(bi)?;
        Some(block.pos(ci))
    }

    /// Capture the canonical anchor token for the reading position at
    /// `(column, y_units)`, using exactly the same block selection as
    /// [`FlowLayout::anchor_at`]: the first block intersecting `y_units`, the
    /// next block below when in a gap, the last block below the column
    /// content, and an empty column falls back to the nearest previous
    /// non-empty column. Out-of-range columns and blank flows return `None`.
    ///
    /// A text line yields the token of its first flow word (including that
    /// fragment's character offset when the line begins inside a long word
    /// split by characters); an image block yields `i:<image>`. The token is
    /// independent of column size, column count and typography, so it can be
    /// resolved after reflow or in the fixed-page layout.
    pub fn token_at(&self, column: usize, y_units: f32) -> Option<String> {
        let (ci, bi) = self.anchor_block_at(column, y_units)?;
        let block = self.flow_columns.get(ci)?.blocks.get(bi)?;
        match &block.kind {
            FlowBlockKind::Line(line) => {
                let word = line.words.first()?;
                Some(word_token(word.canon, word.offset))
            }
            FlowBlockKind::Image(im) => Some(image_token(im.canon)),
        }
    }

    /// Resolve a canonical anchor token (`w:<word>:<char_offset>` or
    /// `i:<image>`) to the flow column and line/image block that currently
    /// holds it. Never re-lays out: the lookup is a binary search over the
    /// fragments recorded when this layout was built.
    ///
    /// Character offsets inside a canonical word that Flow split into several
    /// fragments resolve to the fragment containing that offset; offsets past
    /// the end of the word clamp to its last fragment, and `w:<word>` means
    /// offset 0. Returns `None` for malformed tokens and for tokens that do
    /// not occur in this layout's source book.
    pub fn locate_anchor(&self, token: &str) -> Option<FlowPos> {
        match parse_anchor_token(token)? {
            AnchorToken::Word { word, offset } => {
                let locs = &self.word_locs;
                let start = locs.partition_point(|loc| loc.canon < word);
                if locs.get(start)?.canon != word {
                    return None;
                }
                let end = start + locs[start..].partition_point(|loc| loc.canon == word);
                let within = locs[start..end].partition_point(|loc| loc.offset <= offset);
                let loc = locs[start + within.saturating_sub(1)];
                let block = self.flow_columns.get(loc.column)?.blocks.get(loc.block)?;
                Some(block.pos(loc.column))
            }
            AnchorToken::Image { image } => {
                let loc = (*self.image_locs.get(image as usize)?)?;
                let block = self.flow_columns.get(loc.column)?.blocks.get(loc.block)?;
                Some(block.pos(loc.column))
            }
        }
    }

    /// Locate the text line containing global word ordinal `word`. Ordinals
    /// past the end clamp to the last text line. For a flow without any words
    /// (image-only cover), the first image block is returned; a blank flow
    /// returns `None`.
    pub fn locate_word(&self, word: u32) -> Option<FlowPos> {
        if self.total_words == 0 || self.line_locs.is_empty() {
            return self.flow_columns.iter().enumerate().find_map(|(ci, col)| col.blocks.first().map(|b| b.pos(ci)));
        }
        let target = word.min(self.total_words - 1);
        let loc = *self.line_locs.get(self.line_locs.partition_point(|l| l.word_end <= target))?;
        let block = self.flow_columns.get(loc.column as usize)?.blocks.get(loc.block as usize)?;
        Some(block.pos(loc.column as usize))
    }

    /// Jump target for an original fixed page (TOC/notes/search): the first
    /// block whose `source_page` is `page`, or - when that page has no block
    /// (blank, or text merged into a neighbouring block) - the first block
    /// whose `source_page` is greater, else the last available block. Cover
    /// page 0 resolves to its image block. Returns `None` for a blank flow.
    pub fn locate_page(&self, page: usize) -> Option<FlowPos> {
        // Source pages are non-decreasing across columns and blocks.
        let first_col = self.flow_columns.partition_point(|col| col.info.last_source_page < page);
        for ci in first_col..self.flow_columns.len() {
            let col = &self.flow_columns[ci];
            if col.blocks.is_empty() {
                continue;
            }
            let bi = col.blocks.partition_point(|b| (b.source_page as usize) < page);
            if let Some(block) = col.blocks.get(bi) {
                return Some(block.pos(ci));
            }
        }
        for (ci, col) in self.flow_columns.iter().enumerate().rev() {
            if let Some(block) = col.blocks.last() {
                return Some(block.pos(ci));
            }
        }
        None
    }

    /// Word and source-page range covered by `column`.
    pub fn column_info(&self, column: usize) -> Option<FlowColumnInfo> {
        self.flow_columns.get(column).map(|c| c.info)
    }
}

#[allow(dead_code)]
fn clamp_flow_dim(value: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if value.is_nan() {
        fallback.clamp(lo, hi)
    } else {
        value.clamp(lo, hi)
    }
}

/// Streaming builder for one [`FlowLayout`]: re-breaks original words into
/// paragraphs, wraps them to the column width and paginates blocks greedily.
#[allow(dead_code)]
struct FlowBuilder<'a> {
    fonts: &'a Fonts,
    col_w: f32,
    col_h: f32,
    columns: usize,
    spacing: f32,
    ls: f32,
    image_gap: f32,
    flow_columns: Vec<FlowColumn>,
    /// Y cursor inside the current (last) column.
    y: f32,
    /// Next global word ordinal.
    next_word: u32,
    /// Words accumulated for the line currently being wrapped.
    line_words: Vec<FlowWord>,
    line_w: f32,
}

#[allow(dead_code)]
impl<'a> FlowBuilder<'a> {
    fn new(fonts: &'a Fonts, col_w: f32, col_h: f32, columns: usize) -> Self {
        Self {
            fonts,
            col_w,
            col_h,
            columns: columns.clamp(1, FLOW_MAX_COLUMNS),
            spacing: fonts.spacing(),
            ls: fonts.letter_spacing(),
            image_gap: fonts.image_gap(),
            flow_columns: vec![FlowColumn::empty()],
            y: 0.0,
            next_word: 0,
            line_words: Vec::new(),
            line_w: 0.0,
        }
    }

    /// Horizontal gap before `next` when it follows another word on a line.
    fn gap_before(&self, next: &FlowWord) -> f32 {
        if next.cont {
            // Piece of the same character-split word: only letter spacing.
            self.ls
        } else {
            self.fonts.space_gap(next.run.size)
        }
    }

    fn current_column_has_content(&self) -> bool {
        self.flow_columns.last().map(|c| !c.blocks.is_empty()).unwrap_or(false)
    }

    /// Feed one original fixed-page word (already measured with `fonts`),
    /// carrying its canonical source word ordinal and starting character offset.
    #[allow(clippy::too_many_arguments)]
    fn feed_word(&mut self, run: Run, text: &str, width: f32, cont: bool, canon: u32, offset: u32, source_page: u32) {
        if text.is_empty() {
            return;
        }
        let token = FlowWord {
            run,
            text: text.into(),
            width: if width.is_finite() { width.max(0.0) } else { 0.0 },
            cont,
            source_page,
            canon,
            offset,
        };
        if token.width > self.col_w + FLOW_FIT_EPS {
            self.feed_long_token(token);
        } else {
            self.push_token(token);
        }
    }

    /// Append a token that fits the column width on its own, wrapping first
    /// when it does not fit after the words already on the current line.
    fn push_token(&mut self, token: FlowWord) {
        if self.line_words.is_empty() {
            self.line_w = token.width;
            self.line_words.push(token);
            return;
        }
        let gap = self.gap_before(&token);
        if self.line_w + gap + token.width <= self.col_w + FLOW_FIT_EPS {
            self.line_w += gap + token.width;
            self.line_words.push(token);
        } else {
            self.finish_line(false);
            self.line_w = token.width;
            self.line_words.push(token);
        }
    }

    /// Break an over-wide word (or an already character-split piece) into
    /// fragments that each fit `col_w`, splitting by characters. Every
    /// fragment after the first is a `cont` token, so no word spaces appear
    /// inside the original word. A single glyph wider than the whole column is
    /// emitted on its own (the only case where a fragment can exceed `col_w`).
    fn feed_long_token(&mut self, token: FlowWord) {
        // An over-wide token cannot share a line with anything before it.
        self.finish_line(false);
        let run = token.run;
        let source_page = token.source_page;
        let canon = token.canon;
        let mut next_offset = token.offset;
        let mut piece = String::new();
        let mut piece_w = 0.0f32;
        let mut piece_chars = 0u32;
        let mut flushed = false;
        let mut piece_cont = token.cont;
        for c in token.text.chars() {
            let cw = self.fonts.char_advance(&run, c);
            let next_w = if piece.is_empty() { cw } else { piece_w + self.ls + cw };
            if !piece.is_empty() && next_w > self.col_w + FLOW_FIT_EPS {
                let text = std::mem::take(&mut piece);
                let fragment = FlowWord {
                    run,
                    text: text.into_boxed_str(),
                    width: piece_w,
                    cont: piece_cont,
                    source_page,
                    canon,
                    offset: next_offset,
                };
                next_offset = next_offset.saturating_add(piece_chars);
                flushed = true;
                piece_cont = true;
                piece_w = cw;
                piece_chars = 1;
                self.push_token(fragment);
            } else {
                piece_w = next_w;
                piece_chars += 1;
            }
            piece.push(c);
        }
        if !piece.is_empty() {
            let fragment = FlowWord {
                run,
                text: piece.into_boxed_str(),
                width: piece_w,
                cont: if flushed { true } else { token.cont },
                source_page,
                canon,
                offset: next_offset,
            };
            self.push_token(fragment);
        }
    }

    /// Finish the current paragraph: flush its last line and add the extra
    /// paragraph spacing after it.
    fn finish_paragraph(&mut self) {
        self.finish_line(true);
    }

    /// Move the words of the current line into a block and paginate it. Lines
    /// taller than the whole column (only possible with extreme typography or
    /// a tiny clamped column) are scaled down so no block exceeds `col_h`.
    fn finish_line(&mut self, paragraph_end: bool) {
        if self.line_words.is_empty() {
            self.line_w = 0.0;
            return;
        }
        let mut words = std::mem::take(&mut self.line_words);
        self.line_w = 0.0;

        let line_spacing = self.fonts.line_spacing();
        let max_size = words.iter().fold(0.0f32, |m, w| m.max(w.run.size));
        let size = max_size.max(1.0);
        let mut height = size * line_spacing;
        if !height.is_finite() || height > self.col_h {
            let factor = if height.is_finite() && height > 0.0 { self.col_h / height } else { 0.0 };
            for word in &mut words {
                let shrunk = (word.run.size * factor * (1.0 - 1e-4)).max(0.01);
                if shrunk.is_finite() && shrunk > 0.0 {
                    word.run.size = shrunk;
                    let w = self.fonts.word_width(&word.run, &word.text);
                    word.width = if w.is_finite() { w.max(0.0) } else { 0.0 };
                }
            }
            let shrunk_size = words.iter().fold(0.0f32, |m, w| m.max(w.run.size)).max(0.01);
            height = shrunk_size * line_spacing;
            if !height.is_finite() || height > self.col_h {
                height = self.col_h;
            }
        }
        let baseline = height * BASELINE_RATIO;

        let word_start = self.next_word;
        let word_end = word_start.saturating_add(words.len() as u32);
        self.next_word = word_end;
        // Label the line with the source page of its last word. Labels then
        // stay non-decreasing in reading order, and every original page whose
        // text is laid out ends up owning at least the line that finishes it
        // (a page's tail can share a reflowed line with the next page's head).
        let source_page = words.last().map(|w| w.source_page).unwrap_or(0);

        if self.y + height > self.col_h && self.current_column_has_content() {
            self.flow_columns.push(FlowColumn::empty());
            self.y = 0.0;
        }
        let y = self.y;
        if let Some(column) = self.flow_columns.last_mut() {
            column.blocks.push(FlowBlock {
                y,
                height,
                word: word_start,
                word_end,
                source_page,
                kind: FlowBlockKind::Line(FlowLine { words, baseline }),
            });
        }
        self.y = y + height + if paragraph_end { self.spacing } else { 0.0 };
    }

    /// Flow one inline image (covers included): aspect-correct from natural
    /// pixels, never wider than `col_w` or taller than `col_h`, decorative
    /// images at natural size, real illustrations up to `MAX_ILLUSTRATION_UPSCALE`.
    fn emit_image(&mut self, pix: &Arc<Pixmap>, source_page: u32, canon: u32) {
        let nw = pix.w.max(1) as f32;
        let nh = pix.h.max(1) as f32;
        let decorative = nw.max(nh) <= DECORATIVE_MAX_PX;
        let max_scale = if decorative { 1.0 } else { MAX_ILLUSTRATION_UPSCALE };
        let mut scale = max_scale.min(self.col_w / nw).min(self.col_h / nh);
        if !scale.is_finite() || scale <= 0.0 {
            scale = 1.0;
        }
        let w = (nw * scale).min(self.col_w).max(0.0);
        let h = (nh * scale).min(self.col_h).max(0.0);
        if self.y + h > self.col_h && self.current_column_has_content() {
            self.flow_columns.push(FlowColumn::empty());
            self.y = 0.0;
        }
        let y = self.y;
        let x = ((self.col_w - w) * 0.5).max(0.0);
        let word = self.next_word;
        if let Some(column) = self.flow_columns.last_mut() {
            column.blocks.push(FlowBlock {
                y,
                height: h,
                word,
                word_end: word,
                source_page,
                kind: FlowBlockKind::Image(FlowImage { pix: pix.clone(), x, w, h, canon }),
            });
        }
        // Same breathing room the fixed pagination reserves for an inline image.
        self.y = y + h + self.image_gap + self.spacing;
    }

    /// Finalize column info, the word-location index and the public layout.
    fn finish(mut self, total_source_pages: usize) -> FlowLayout {
        let mut line_locs: Vec<FlowLineLoc> = Vec::new();
        let mut word_locs: Vec<FlowWordLoc> = Vec::new();
        let mut image_locs: Vec<Option<FlowBlockRef>> = Vec::new();
        for (ci, column) in self.flow_columns.iter_mut().enumerate() {
            if let (Some(first), Some(last)) = (column.blocks.first(), column.blocks.last()) {
                column.info = FlowColumnInfo {
                    first_source_page: first.source_page as usize,
                    last_source_page: last.source_page as usize,
                    start_word: first.word,
                    end_word: last.word_end,
                };
                if ci <= u32::MAX as usize {
                    for (bi, block) in column.blocks.iter().enumerate() {
                        match &block.kind {
                            FlowBlockKind::Line(line) => {
                                if bi <= u32::MAX as usize {
                                    line_locs.push(FlowLineLoc { column: ci as u32, block: bi as u32, word_end: block.word_end });
                                }
                                for word in &line.words {
                                    word_locs.push(FlowWordLoc {
                                        canon: word.canon,
                                        offset: word.offset,
                                        column: ci,
                                        block: bi,
                                    });
                                }
                            }
                            FlowBlockKind::Image(im) => {
                                let slot = im.canon as usize;
                                if slot >= image_locs.len() {
                                    image_locs.resize(slot + 1, None);
                                }
                                image_locs[slot] = Some(FlowBlockRef { column: ci, block: bi });
                            }
                        }
                    }
                }
            }
        }
        let column_count = self.flow_columns.len().max(1);
        let columns = self.columns.clamp(1, FLOW_MAX_COLUMNS);
        let rows = column_count.div_ceil(columns).max(1);
        FlowLayout {
            col_w: self.col_w,
            col_h: self.col_h,
            columns,
            column_count,
            rows,
            total_words: self.next_word,
            total_source_pages,
            fonts: self.fonts.clone(),
            flow_columns: std::mem::take(&mut self.flow_columns),
            line_locs,
            word_locs,
            image_locs,
            scenes: Mutex::new(HashMap::new()),
        }
    }
}

// ---------------------------------------------------------------------------
// Search index
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
    rect: [f32; 4],
}

struct PageSearch {
    /// Normalised visible text: words separated by single spaces.
    text: String,
    /// Lowercased `text` used for matching.
    folded: String,
    /// For non-ASCII pages: folded byte index -> byte index of the source
    /// character in `text`. Empty when the mapping is the identity (ASCII).
    map: Vec<u32>,
    spans: Vec<Span>,
}

impl PageSearch {
    fn new(text: String, spans: Vec<Span>) -> Self {
        let (folded, map) = if text.is_ascii() {
            (text.to_ascii_lowercase(), Vec::new())
        } else {
            fold_with_map(&text)
        };
        Self { text, folded, map, spans }
    }

    fn orig_range(&self, fs: usize, fe: usize) -> (usize, usize) {
        if self.map.is_empty() {
            return (fs.min(self.text.len()), fe.min(self.text.len()));
        }
        let os = self.map.get(fs).copied().map(|v| v as usize).unwrap_or(self.text.len()).min(self.text.len());
        let last_start = fe.saturating_sub(1);
        let last = self.map.get(last_start).copied().map(|v| v as usize).unwrap_or(os).min(self.text.len());
        let oe = self
            .text
            .get(last..)
            .and_then(|s| s.chars().next())
            .map(|c| last + c.len_utf8())
            .unwrap_or(self.text.len())
            .min(self.text.len());
        (os, oe.max(os))
    }
}

fn fold_with_map(text: &str) -> (String, Vec<u32>) {
    let mut folded = String::with_capacity(text.len());
    let mut map: Vec<u32> = Vec::with_capacity(text.len());
    let mut buf = [0u8; 4];
    for (i, ch) in text.char_indices() {
        for lc in ch.to_lowercase() {
            let s: &str = lc.encode_utf8(&mut buf);
            folded.push_str(s);
            for _ in 0..s.len() {
                map.push(i as u32);
            }
        }
    }
    (folded, map)
}

// ---------------------------------------------------------------------------
// XHTML tokenizer
// ---------------------------------------------------------------------------

struct Tokenizer<'a> {
    data: &'a [u8],
    pos: usize,
    skip_until: Option<String>,
}

enum Tok {
    Text(String),
    Start { name: String, attrs: Vec<(String, String)>, self_close: bool },
    End(String),
}

impl<'a> Tokenizer<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, skip_until: None }
    }

    fn next(&mut self) -> Option<Tok> {
        loop {
            let tok = self.read_token()?;
            if let Some(skip) = self.skip_until.clone() {
                if let Tok::End(name) = &tok {
                    if *name == skip {
                        self.skip_until = None;
                    }
                }
                continue;
            }
            match tok {
                Tok::Start { ref name, self_close, .. }
                    if !self_close && matches!(name.as_str(), "script" | "style" | "head" | "title") =>
                {
                    self.skip_until = Some(name.clone());
                    continue;
                }
                other => return Some(other),
            }
        }
    }

    fn read_token(&mut self) -> Option<Tok> {
        loop {
            if self.pos >= self.data.len() {
                return None;
            }
            if self.data[self.pos] != b'<' {
                let start = self.pos;
                let end = find_byte(self.data, start, b'<').unwrap_or(self.data.len());
                self.pos = end;
                let text = String::from_utf8_lossy(&self.data[start..end]).into_owned();
                return Some(Tok::Text(decode_entities(&text)));
            }
            if self.data[self.pos..].starts_with(b"<!--") {
                let from = self.pos + 4;
                self.pos = match find_bytes(self.data, from, b"-->") { Some(e) => e + 3, None => self.data.len() };
                continue;
            }
            if self.data[self.pos..].starts_with(b"<![CDATA[") {
                let start = self.pos + 9;
                let (end, next) = match find_bytes(self.data, start, b"]]>") {
                    Some(e) => (e, e + 3),
                    None => (self.data.len(), self.data.len()),
                };
                self.pos = next;
                let text = String::from_utf8_lossy(&self.data[start..end]).into_owned();
                return Some(Tok::Text(text));
            }
            if self.data[self.pos..].starts_with(b"<?") {
                let from = self.pos + 2;
                self.pos = match find_bytes(self.data, from, b"?>") { Some(e) => e + 2, None => self.data.len() };
                continue;
            }
            // Scan to the closing '>' while honouring quoted attribute values.
            let mut i = self.pos + 1;
            let mut quote = 0u8;
            while i < self.data.len() {
                let b = self.data[i];
                if quote != 0 {
                    if b == quote {
                        quote = 0;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = b;
                } else if b == b'>' {
                    break;
                }
                i += 1;
            }
            if i >= self.data.len() {
                self.pos = self.data.len();
                return None;
            }
            let raw = String::from_utf8_lossy(&self.data[self.pos + 1..i]).into_owned();
            self.pos = i + 1;
            let raw = raw.trim();
            if raw.is_empty() || raw.starts_with('!') || raw.starts_with('?') {
                continue;
            }
            if let Some(rest) = raw.strip_prefix('/') {
                let full = tag_name(rest).to_ascii_lowercase();
                if full.is_empty() {
                    continue;
                }
                return Some(Tok::End(local_name(&full).to_string()));
            }
            let self_close = raw.ends_with('/');
            let body = raw.trim_end_matches('/');
            let full = tag_name(body).to_ascii_lowercase();
            if full.is_empty() {
                continue;
            }
            let attrs = tag_attrs(body);
            return Some(Tok::Start { name: local_name(&full).to_string(), attrs, self_close });
        }
    }
}

fn find_byte(data: &[u8], from: usize, byte: u8) -> Option<usize> {
    data.get(from..)?.iter().position(|&b| b == byte).map(|p| from + p)
}

fn find_bytes(data: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || from >= data.len() {
        return None;
    }
    data[from..].windows(needle.len()).position(|w| w == needle).map(|p| from + p)
}

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn tag_name(raw: &str) -> &str {
    raw.split(|c: char| c.is_whitespace() || c == '/' || c == '>').next().unwrap_or("")
}

fn tag_attrs(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    // Skip the tag name.
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        if start == i {
            break;
        }
        let name = raw[start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                value = raw[vstart..i].to_string();
                i += 1;
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = raw[vstart..i].to_string();
            }
        }
        out.push((name, decode_entities(&value)));
    }
    out
}

/// Exact attribute lookup (attribute names are stored lowercased).
fn xml_attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

/// Attribute lookup ignoring a namespace prefix (`xlink:href` -> `href`).
fn attr_local<'a>(attrs: &'a [(String, String)], local: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == local || k.rsplit_once(':').map(|(_, l)| l == local).unwrap_or(false))
        .map(|(_, v)| v.as_str())
}

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        let semi = match tail.find(';') {
            Some(s) if s <= 12 => s,
            _ => {
                out.push('&');
                rest = tail;
                continue;
            }
        };
        let entity = &tail[..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            "ensp" | "emsp" | "thinsp" => Some(' '),
            "mdash" => Some('\u{2014}'),
            "ndash" => Some('\u{2013}'),
            "hellip" => Some('\u{2026}'),
            "lsquo" => Some('\u{2018}'),
            "rsquo" => Some('\u{2019}'),
            "ldquo" => Some('\u{201C}'),
            "rdquo" => Some('\u{201D}'),
            "bull" => Some('\u{2022}'),
            "middot" => Some('\u{00B7}'),
            "copy" => Some('\u{00A9}'),
            "reg" => Some('\u{00AE}'),
            "trade" => Some('\u{2122}'),
            "deg" => Some('\u{00B0}'),
            "plusmn" => Some('\u{00B1}'),
            "times" => Some('\u{00D7}'),
            "divide" => Some('\u{00F7}'),
            "frac12" => Some('\u{00BD}'),
            "frac14" => Some('\u{00BC}'),
            "frac34" => Some('\u{00BE}'),
            "laquo" => Some('\u{00AB}'),
            "raquo" => Some('\u{00BB}'),
            "pound" => Some('\u{00A3}'),
            "euro" => Some('\u{20AC}'),
            "yen" => Some('\u{00A5}'),
            "cent" => Some('\u{00A2}'),
            "sect" => Some('\u{00A7}'),
            "para" => Some('\u{00B6}'),
            "dagger" => Some('\u{2020}'),
            "Dagger" => Some('\u{2021}'),
            "permil" => Some('\u{2030}'),
            "prime" => Some('\u{2032}'),
            "Prime" => Some('\u{2033}'),
            "larr" => Some('\u{2190}'),
            "rarr" => Some('\u{2192}'),
            "uarr" => Some('\u{2191}'),
            "darr" => Some('\u{2193}'),
            "harr" => Some('\u{2194}'),
            "eacute" => Some('\u{00E9}'),
            "egrave" => Some('\u{00E8}'),
            "agrave" => Some('\u{00E0}'),
            "ccedil" => Some('\u{00E7}'),
            "uuml" => Some('\u{00FC}'),
            "ouml" => Some('\u{00F6}'),
            "auml" => Some('\u{00E4}'),
            "szlig" => Some('\u{00DF}'),
            "ntilde" => Some('\u{00F1}'),
            "shy" => Some('\u{00AD}'),
            other => {
                if let Some(num) = other.strip_prefix('#') {
                    let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num.parse::<u32>().ok()
                    };
                    code.and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------------------
// Paths, archive lookups and OPF helpers
// ---------------------------------------------------------------------------

fn resolve_href(base: &str, href: &str) -> String {
    let href = href.trim();
    let href = href.split('#').next().unwrap_or(href);
    let href = href.split('?').next().unwrap_or(href);
    let href = href.replace('\\', "/");
    if href.is_empty() {
        return base.trim_start_matches("./").to_string();
    }
    let href = href.strip_prefix("./").unwrap_or(&href);
    if href.starts_with('/') {
        return href.trim_start_matches('/').to_string();
    }
    let mut parts: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    parts.pop();
    for seg in href.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = crate::pdf::parse::hex_val(bytes[i + 1]);
            let lo = crate::pdf::parse::hex_val(bytes[i + 2]);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Fast archive lookup by normalised (and case-insensitive / percent-decoded)
/// name, replacing linear scans of the central directory on every image.
struct ZipIndex {
    exact: HashMap<String, usize>,
    lower: HashMap<String, usize>,
}

impl ZipIndex {
    fn new(zip: &Archive) -> Self {
        let mut exact = HashMap::with_capacity(zip.entries.len());
        let mut lower = HashMap::with_capacity(zip.entries.len());
        for (i, e) in zip.entries.iter().enumerate() {
            let name = e.name.trim_start_matches("./").replace('\\', "/");
            lower.entry(name.to_ascii_lowercase()).or_insert(i);
            exact.entry(name).or_insert(i);
        }
        Self { exact, lower }
    }

    fn find(&self, path: &str) -> Option<usize> {
        let cleaned = path.trim().replace('\\', "/");
        let p = cleaned.trim_start_matches("./").trim_start_matches('/');
        if p.is_empty() {
            return None;
        }
        if let Some(&i) = self.exact.get(p) {
            return Some(i);
        }
        if let Some(&i) = self.lower.get(&p.to_ascii_lowercase()) {
            return Some(i);
        }
        let decoded = percent_decode(p);
        if decoded != p {
            if let Some(&i) = self.exact.get(&decoded) {
                return Some(i);
            }
            if let Some(&i) = self.lower.get(&decoded.to_ascii_lowercase()) {
                return Some(i);
            }
        }
        // Unique-basename fallback for books whose relative paths are off.
        let want = decoded.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
        if want.is_empty() {
            return None;
        }
        let mut hit: Option<usize> = None;
        for (name, &i) in &self.lower {
            if name.rsplit('/').next() == Some(want.as_str()) {
                if hit.is_some() && hit != Some(i) {
                    return None;
                }
                hit = Some(i);
            }
        }
        hit
    }
}

fn extension_lower(name: &str) -> String {
    let clean = name.split('#').next().unwrap_or(name);
    let clean = clean.split('?').next().unwrap_or(clean);
    let base = clean.rsplit(['/', '\\']).next().unwrap_or(clean);
    match base.rsplit_once('.') {
        Some((_, ext)) => ext.to_ascii_lowercase(),
        None => String::new(),
    }
}

fn is_raster_ext(name: &str) -> bool {
    matches!(
        extension_lower(name).as_str(),
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "ico" | "tga" | "pnm" | "ppm" | "pgm" | "pbm"
    )
}

fn is_raster_media(mime: &str) -> bool {
    mime.starts_with("image/") && !mime.contains("svg")
}

fn is_svg_item(name: &str, mime: &str) -> bool {
    mime.contains("svg") || extension_lower(name) == "svg"
}

fn is_raster_item(name: &str, mime: &str) -> bool {
    is_raster_media(mime) || is_raster_ext(name)
}

struct ManifestItem {
    id: String,
    href: String,
    media_type: String,
    properties: String,
}

/// First image of a chapter, if it has one.
fn first_image_pix(chapter: &Chapter) -> Option<Arc<Pixmap>> {
    chapter.items.iter().find_map(|it| match it {
        Item::Image(im) => Some(im.pix.clone()),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// Minimal XML helpers (package document, nav, NCX)
// ---------------------------------------------------------------------------

/// Scan every start tag in `xml`, skipping comments, CDATA, PIs and doctypes.
/// The callback receives the lowercased full tag name, parsed attributes, the
/// byte offset just after the tag and whether the tag was self-closing.
fn scan_start_tags(xml: &str, mut f: impl FnMut(&str, &[(String, String)], usize, bool)) {
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else { break; };
        let p = i + rel;
        if bytes[p..].starts_with(b"<!--") {
            i = find_bytes(bytes, p + 4, b"-->").map(|e| e + 3).unwrap_or(bytes.len());
            continue;
        }
        if bytes[p..].starts_with(b"<![CDATA[") {
            i = find_bytes(bytes, p + 9, b"]]>").map(|e| e + 3).unwrap_or(bytes.len());
            continue;
        }
        if bytes[p..].starts_with(b"<?") {
            i = find_bytes(bytes, p + 2, b"?>").map(|e| e + 2).unwrap_or(bytes.len());
            continue;
        }
        let mut j = p + 1;
        let mut quote = 0u8;
        while j < bytes.len() {
            let b = bytes[j];
            if quote != 0 {
                if b == quote {
                    quote = 0;
                }
            } else if b == b'"' || b == b'\'' {
                quote = b;
            } else if b == b'>' {
                break;
            }
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let raw = &xml[p + 1..j];
        i = j + 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.starts_with('?') || trimmed.starts_with('/') {
            continue;
        }
        let self_close = trimmed.ends_with('/');
        let body = trimmed.trim_end_matches('/');
        let name = tag_name(body).to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let attrs = tag_attrs(body);
        f(&name, &attrs, j + 1, self_close);
    }
}

/// All start tags whose local name matches `name` (namespace prefix ignored).
fn elements(xml: &str, name: &str) -> Vec<Vec<(String, String)>> {
    let want = local_name(name).to_ascii_lowercase();
    let mut out = Vec::new();
    scan_start_tags(xml, |tag, attrs, _, _| {
        if local_name(tag) == want {
            out.push(attrs.to_vec());
        }
    });
    out
}

fn find_attr_in(xml: &str, tag: &str, attr: &str) -> Option<String> {
    for attrs in elements(xml, tag) {
        if let Some(v) = xml_attr(&attrs, attr) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn strip_tags(s: &str) -> String {
    if !s.contains('<') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        if c == '<' {
            in_tag = true;
        } else if c == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(c);
        }
    }
    out
}

/// Text contents (entities decoded, whitespace collapsed) of every element
/// whose local name matches `tag`, in document order.
fn extract_tag_texts(xml: &str, tag: &str) -> Vec<String> {
    let want = local_name(tag).to_ascii_lowercase();
    let lower = xml.to_ascii_lowercase();
    let mut found: Vec<(String, usize, bool)> = Vec::new();
    scan_start_tags(xml, |name, _attrs, body_start, self_close| {
        if local_name(name) == want {
            found.push((name.to_string(), body_start, self_close));
        }
    });
    let mut out = Vec::new();
    for (name, body_start, self_close) in found {
        if self_close || body_start > xml.len() {
            continue;
        }
        let close_pat = format!("</{}", name);
        let mut search_from = body_start;
        let close_start = loop {
            let Some(rel) = lower[search_from..].find(&close_pat) else { break None; };
            let pos = search_from + rel;
            let after = lower.as_bytes().get(pos + close_pat.len()).copied().unwrap_or(b'>');
            if after == b'>' || after.is_ascii_whitespace() {
                break Some(pos);
            }
            search_from = pos + 2;
        };
        let Some(close_start) = close_start else { continue; };
        if close_start < body_start {
            continue;
        }
        let inner = strip_tags(&xml[body_start..close_start]);
        let decoded = decode_entities(inner.trim());
        let cleaned = collapse_whitespace(&decoded);
        if !cleaned.is_empty() {
            out.push(cleaned);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Table of contents (EPUB3 nav document and EPUB2 NCX)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct RawToc {
    title: String,
    href: Option<String>,
    depth: usize,
}

/// Locate and parse the book's navigation document. Prefers the EPUB3 nav
/// document when it yields entries, otherwise the EPUB2 NCX.
fn parse_toc_source(zip: &Archive, index: &ZipIndex, opf_path: &str, manifest: &[ManifestItem], spine_toc: Option<&str>) -> (Vec<RawToc>, String) {
    // EPUB3 navigation document: `properties="nav"` (or an id/href fallback).
    let nav_item = manifest
        .iter()
        .find(|m| m.properties.split_whitespace().any(|p| p.eq_ignore_ascii_case("nav")))
        .or_else(|| {
            manifest
                .iter()
                .find(|m| m.media_type.contains("html") && (m.id.eq_ignore_ascii_case("nav") || m.href.to_ascii_lowercase().contains("nav")))
        });
    let mut nav_entries: Vec<RawToc> = Vec::new();
    let mut nav_path = String::new();
    if let Some(m) = nav_item {
        nav_path = resolve_href(opf_path, &m.href);
        if let Some(e) = index.find(&nav_path) {
            if let Ok(data) = zip.read(e) {
                nav_entries = parse_nav_entries(&data);
            }
        }
    }
    if !nav_entries.is_empty() {
        return (nav_entries, nav_path);
    }

    // EPUB2 NCX: selected by `<spine toc="...">`, NCX media type, id or name.
    let ncx_item = spine_toc
        .and_then(|id| manifest.iter().find(|m| m.id == id))
        .or_else(|| manifest.iter().find(|m| m.media_type == "application/x-dtbncx+xml"))
        .or_else(|| manifest.iter().find(|m| m.id.eq_ignore_ascii_case("ncx") || extension_lower(&m.href) == "ncx"));
    if let Some(m) = ncx_item {
        let path = resolve_href(opf_path, &m.href);
        if let Some(e) = index.find(&path) {
            if let Ok(data) = zip.read(e) {
                return (parse_ncx_entries(&data), path);
            }
        }
    }
    (Vec::new(), String::new())
}

fn parse_ncx_entries(data: &[u8]) -> Vec<RawToc> {
    struct Pending {
        depth: usize,
        title: String,
        href: Option<String>,
        /// Slot reserved in the output when the navPoint was opened, so the
        /// parent always precedes its nested children in document order.
        slot: usize,
    }
    let mut tok = Tokenizer::new(data);
    let mut out = Vec::new();
    let mut stack: Vec<Pending> = Vec::new();
    let mut in_map = false;
    let mut in_text = false;
    while let Some(t) = tok.next() {
        match t {
            Tok::Start { name, attrs, .. } => match name.as_str() {
                "navmap" => in_map = true,
                "navpoint" if in_map => {
                    let depth = stack.len();
                    let slot = out.len();
                    out.push(RawToc { title: String::new(), href: None, depth });
                    stack.push(Pending { depth, title: String::new(), href: None, slot });
                }
                "text" => in_text = in_map && !stack.is_empty(),
                "content" if in_map => {
                    if let Some(p) = stack.last_mut() {
                        if p.href.is_none() {
                            p.href = attr_local(&attrs, "src").or_else(|| attr_local(&attrs, "href")).map(str::to_string);
                        }
                    }
                }
                _ => {}
            },
            Tok::Text(text) => {
                if in_text {
                    if let Some(p) = stack.last_mut() {
                        p.title.push_str(&text);
                    }
                }
            }
            Tok::End(name) => match name.as_str() {
                "navmap" => {
                    in_map = false;
                    stack.clear();
                }
                "navpoint" => {
                    if let Some(p) = stack.pop() {
                        if let Some(slot) = out.get_mut(p.slot) {
                            *slot = RawToc { title: collapse_whitespace(&p.title), href: p.href, depth: p.depth };
                        }
                    }
                }
                "text" => in_text = false,
                _ => {}
            },
        }
    }
    out
}

fn parse_nav_entries(data: &[u8]) -> Vec<RawToc> {
    struct PendingLink {
        depth: usize,
        title: String,
        href: Option<String>,
    }
    let mut tok = Tokenizer::new(data);
    // One group per <nav>: (marked as the toc, entries).
    let mut groups: Vec<(bool, Vec<RawToc>)> = Vec::new();
    let mut in_nav = false;
    let mut nav_marked = false;
    let mut nav_entries: Vec<RawToc> = Vec::new();
    let mut ol_depth = 0usize;
    let mut link: Option<PendingLink> = None;
    while let Some(t) = tok.next() {
        match t {
            Tok::Start { name, attrs, .. } => match name.as_str() {
                "nav" => {
                    in_nav = true;
                    ol_depth = 0;
                    link = None;
                    nav_entries = Vec::new();
                    let ty_toc = attr_local(&attrs, "type").map(|v| v.split_whitespace().any(|t| t.eq_ignore_ascii_case("toc"))).unwrap_or(false);
                    let role_toc = attr_local(&attrs, "role").map(|v| v.split_whitespace().any(|t| t.eq_ignore_ascii_case("doc-toc"))).unwrap_or(false);
                    let id_toc = xml_attr(&attrs, "id").map(|v| v.eq_ignore_ascii_case("toc")).unwrap_or(false);
                    nav_marked = ty_toc || role_toc || id_toc;
                }
                "ol" if in_nav => ol_depth += 1,
                "a" if in_nav && ol_depth > 0 => {
                    link = Some(PendingLink {
                        depth: ol_depth - 1,
                        title: String::new(),
                        href: attr_local(&attrs, "href").map(str::to_string),
                    });
                }
                _ => {}
            },
            Tok::Text(text) => {
                if let Some(l) = link.as_mut() {
                    l.title.push_str(&text);
                }
            }
            Tok::End(name) => match name.as_str() {
                "a" => {
                    if let Some(l) = link.take() {
                        if in_nav {
                            nav_entries.push(RawToc { title: collapse_whitespace(&l.title), href: l.href, depth: l.depth });
                        }
                    }
                }
                "ol" if in_nav => ol_depth = ol_depth.saturating_sub(1),
                "nav" if in_nav => {
                    in_nav = false;
                    link = None;
                    groups.push((nav_marked, std::mem::take(&mut nav_entries)));
                }
                _ => {}
            },
        }
    }
    if in_nav && !nav_entries.is_empty() {
        groups.push((nav_marked, nav_entries));
    }
    if let Some((_, entries)) = groups.iter().find(|(marked, entries)| *marked && !entries.is_empty()) {
        return entries.clone();
    }
    groups.into_iter().find(|(_, entries)| !entries.is_empty()).map(|(_, entries)| entries).unwrap_or_default()
}

fn fallback_toc_title(href: &str) -> String {
    let path = href.split('#').next().unwrap_or(href);
    let path = path.split('?').next().unwrap_or(path);
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let decoded = percent_decode(name);
    if decoded.is_empty() { "Untitled".to_string() } else { decoded }
}

fn build_toc(
    raw: &[RawToc],
    doc_path: &str,
    opf_path: &str,
    index: &ZipIndex,
    chapter_by_entry: &HashMap<usize, usize>,
    first_page: &[usize],
    page_count: usize,
) -> Vec<TocEntry> {
    let mut out = Vec::new();
    if page_count == 0 {
        return out;
    }
    for r in raw {
        let Some(href) = r.href.as_deref().map(str::trim).filter(|h| !h.is_empty()) else { continue; };
        let lower = href.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:") || lower.starts_with("javascript:") {
            continue;
        }
        let mut target = if doc_path.is_empty() { None } else { index.find(&resolve_href(doc_path, href)) };
        if target.is_none() {
            target = index.find(&resolve_href(opf_path, href));
        }
        let Some(entry) = target else { continue; };
        let Some(&ch) = chapter_by_entry.get(&entry) else { continue; };
        let Some(&page) = first_page.get(ch) else { continue; };
        if page == usize::MAX {
            continue;
        }
        let title = if r.title.trim().is_empty() { fallback_toc_title(href) } else { r.title.trim().to_string() };
        out.push(TocEntry::new(title, page.min(page_count - 1), r.depth));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_bounds(scene: &Scene) -> Vec<Rect> {
        scene
            .draws
            .iter()
            .filter_map(|d| match d {
                Draw::Image { bounds, .. } => Some(*bounds),
                _ => None,
            })
            .collect()
    }

    fn count_fills(scene: &Scene) -> usize {
        scene.draws.iter().filter(|d| matches!(d, Draw::Fill { .. })).count()
    }

    #[test]
    fn public_api_defaults_and_marker_traits() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Epub>();
        assert_send_sync::<EpubStyle>();
        let style = EpubStyle::default();
        assert_eq!(style.font_size, 30.0);
        assert_eq!(style.line_spacing, 1.42);
        assert_eq!(style.letter_spacing, 0.0);
        assert_eq!(style.paragraph_spacing, 4.0);
        for face in [&style.body, &style.bold, &style.italic, &style.bold_italic] {
            assert!(face.units_per_em().unwrap_or(0.0) > 0.0, "default faces are usable");
        }
        assert!(PAGE_W == 1000.0 && PAGE_H == 1400.0);
    }

    // -- Synthetic packages: EPUB3 nav/cover-image, EPUB2 guide/NCX --------

    struct TempEpub {
        path: std::path::PathBuf,
    }

    impl Drop for TempEpub {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    /// Build a tiny stored (uncompressed) ZIP archive for end-to-end tests.
    fn stored_zip(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        let mut central: Vec<u8> = Vec::new();
        for (name, data) in entries {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let len = data.len() as u32;
            let name_bytes = name.as_bytes();
            out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn write_temp_epub(tag: &str, entries: &[(&str, Vec<u8>)]) -> TempEpub {
        let path = std::env::temp_dir().join(format!("ketab-epub-test-{tag}-{}.epub", std::process::id()));
        std::fs::write(&path, stored_zip(entries)).expect("write temp epub");
        TempEpub { path }
    }

    fn solid_png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        let mut out = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut out);
        image::ImageEncoder::write_image(encoder, &rgba, w, h, image::ExtendedColorType::Rgba8).expect("encode PNG");
        out
    }

    const CONTAINER_XML: &str = r#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;

    #[test]
    fn epub3_properties_cover_and_nested_nav_are_supported() {
        let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id">
 <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Synthetic &amp; Book</dc:title><dc:creator>Doe, Jane &amp; Co</dc:creator></metadata>
 <manifest>
  <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
  <item id="pic" href="images/cover.png" media-type="image/png" properties="cover-image"/>
  <item id="c1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
  <item id="c2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>
 </manifest>
 <spine><itemref idref="c1"/><itemref idref="c2"/></spine>
</package>"#;
        let nav = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><head><title>Nav</title></head><body>
<nav epub:type="landmarks"><ol><li><a href="text/ch2.xhtml">Landmark</a></li></ol></nav>
<nav epub:type="toc" id="toc"><ol>
 <li><a href="text/ch1.xhtml">One &amp; Only</a><ol><li><a href="text/ch1.xhtml#s1">Sub section</a></li></ol></li>
 <li><a href="text/ch2.xhtml"></a></li>
</ol></nav></body></html>"#;
        let ch1 = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><body>
<h1>Chapter One</h1>
<p>Hello <b>bold</b> and <i>italic</i> and <b><i>both</i></b> words with a missing <img src="../images/missing.jpg" alt="gone"/> picture and a tiny logo <img src="../images/cover.png" width="30"/> here.</p>
<p>Second paragraph with enough words to wrap across a line so that pagination and search have something to lay out.</p>
<p>Café déjà vu.</p>
</body></html>"#;
        let ch2 = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><body><h2>Two</h2><p>Final chapter target.</p></body></html>"#;
        let book = write_temp_epub(
            "epub3",
            &[
                ("mimetype", b"application/epub+zip".to_vec()),
                ("META-INF/container.xml", CONTAINER_XML.as_bytes().to_vec()),
                ("OEBPS/content.opf", opf.as_bytes().to_vec()),
                ("OEBPS/nav.xhtml", nav.as_bytes().to_vec()),
                ("OEBPS/text/ch1.xhtml", ch1.as_bytes().to_vec()),
                ("OEBPS/text/ch2.xhtml", ch2.as_bytes().to_vec()),
                ("OEBPS/images/cover.png", solid_png(60, 100, [200, 40, 40])),
            ],
        );
        let epub = Epub::open(&book.path).expect("EPUB3 opens");
        assert_eq!(epub.title, "Synthetic & Book");
        assert_eq!(epub.author.as_deref(), Some("Doe, Jane & Co"));
        let cover = epub.cover_pixmap().expect("properties=cover-image decoded");
        assert_eq!((cover.w, cover.h), (60, 100));

        let toc = epub.toc();
        assert_eq!(toc.len(), 3, "toc entries: {toc:?}");
        assert_eq!((toc[0].title.as_str(), toc[0].page, toc[0].depth), ("One & Only", 0, 0));
        assert_eq!((toc[1].title.as_str(), toc[1].page, toc[1].depth), ("Sub section", 0, 1));
        assert_eq!((toc[2].title.as_str(), toc[2].page, toc[2].depth), ("ch2.xhtml", 1, 0), "missing link text falls back to the chapter base name");
        assert_eq!(epub.page_count(), 2);

        let scene = epub.scene(0).expect("chapter 1 scene");
        let imgs = image_bounds(&scene);
        assert_eq!(imgs.len(), 1, "the missing image is skipped, the real one drawn");
        assert!((imgs[0].width() - 30.0).abs() < 0.01 && (imgs[0].height() - 50.0).abs() < 0.01, "width hint with aspect: {:?}", imgs[0]);
        assert!(count_fills(&scene) > 30, "text is drawn around the images");
        let hits = epub.search("bold and italic");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].page, 0);
        assert_eq!(hits[0].rects.len(), 3, "three words highlighted");
        assert!(hits[0].preview.contains("bold and italic"), "preview: {:?}", hits[0].preview);
        assert_eq!(epub.search("TWO").len(), 1);
        assert_eq!(epub.search("TWO")[0].page, 1);
        // Unicode case folding with a non-ASCII page exercises the folded-offset map.
        for query in ["CAFÉ DÉJÀ", "café déjà", "  Café   DÉJÀ  "] {
            let hits = epub.search(query);
            assert_eq!(hits.len(), 1, "query {query:?}: {hits:?}");
            assert_eq!((hits[0].page, hits[0].rects.len()), (0, 2), "query {query:?}: {hits:?}");
            assert!(hits[0].preview.contains("Café déjà vu"), "preview keeps original text: {:?}", hits[0].preview);
        }
        assert_eq!(epub.search("déjà").len(), 1);
        assert!(epub.search("déjà vu").first().map(|h| h.preview.contains("déjà vu")).unwrap_or(false));
    }

    #[test]
    fn epub2_guide_cover_and_nested_ncx_are_supported() {
        let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="id">
 <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf"><dc:title>Guide Book</dc:title><dc:creator opf:role="aut">A. Author</dc:creator></metadata>
 <manifest>
  <item id="coverpage" href="cover.xhtml" media-type="application/xhtml+xml"/>
  <item id="c1" href="chapter1.xhtml" media-type="application/xhtml+xml"/>
  <item id="img" href="images/cover.png" media-type="image/png"/>
  <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
 </manifest>
 <spine toc="ncx"><itemref idref="coverpage"/><itemref idref="c1"/></spine>
 <guide><reference type="cover" title="Cover" href="cover.xhtml"/></guide>
</package>"#;
        let cover_page = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><body><div><img src="images/cover.png" width="60" height="100"/></div></body></html>"#;
        let ch1 = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>First</h1><p id="part">The chapter text begins here.</p></body></html>"#;
        let ncx = r#"<?xml version="1.0" encoding="UTF-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1"><head><meta name="dtb:uid" content="x"/></head><docTitle><text>Guide Book</text></docTitle>
<navMap>
 <navPoint id="n1" playOrder="1"><navLabel><text>Cover &amp; Start</text></navLabel><content src="cover.xhtml"/>
  <navPoint id="n1a" playOrder="2"><navLabel><text>Inside &#8212; Chapter</text></navLabel><content src="chapter1.xhtml#part"/></navPoint>
 </navPoint>
 <navPoint id="n2" playOrder="3"><content src="chapter1.xhtml"/></navPoint>
</navMap></ncx>"#;
        let book = write_temp_epub(
            "epub2",
            &[
                ("mimetype", b"application/epub+zip".to_vec()),
                ("META-INF/container.xml", CONTAINER_XML.as_bytes().to_vec()),
                ("OEBPS/content.opf", opf.as_bytes().to_vec()),
                ("OEBPS/cover.xhtml", cover_page.as_bytes().to_vec()),
                ("OEBPS/chapter1.xhtml", ch1.as_bytes().to_vec()),
                ("OEBPS/toc.ncx", ncx.as_bytes().to_vec()),
                ("OEBPS/images/cover.png", solid_png(60, 100, [30, 90, 200])),
            ],
        );
        let epub = Epub::open(&book.path).expect("EPUB2 opens");
        assert_eq!(epub.title, "Guide Book");
        assert_eq!(epub.author.as_deref(), Some("A. Author"));
        let cover = epub.cover_pixmap().expect("cover discovered from the guide page");
        assert_eq!((cover.w, cover.h), (60, 100));
        assert_eq!(epub.page_count(), 2);
        assert_eq!(
            epub.toc().iter().map(|e| (e.title.as_str(), e.page, e.depth)).collect::<Vec<_>>(),
            vec![("Cover & Start", 0, 0), ("Inside \u{2014} Chapter", 1, 1), ("chapter1.xhtml", 1, 0)],
            "NCX entries keep nesting depth and decode titles"
        );
        let scene = epub.scene(0).expect("cover page scene");
        let imgs = image_bounds(&scene);
        assert_eq!(imgs.len(), 1, "image-only guide cover is drawn");
        let b = imgs[0];
        assert!((b.width() - 840.0).abs() < 0.5 && (b.height() - 1400.0).abs() < 0.5, "cover fills the page aspect-correctly: {b:?}");
        assert!((b.x0 - 80.0).abs() < 0.5 && b.y0.abs() < 0.5, "cover centred: {b:?}");
        let c1 = epub.scene(1).expect("chapter scene");
        assert!(count_fills(&c1) > 20, "second chapter text drawn");
        assert_eq!(epub.search("chapter text begins")[0].page, 1);
    }

    #[test]
    fn fallback_cover_uses_first_image_only_chapter() {
        let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="id">
 <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>No Metadata Cover</dc:title></metadata>
 <manifest>
  <item id="first" href="first.xhtml" media-type="application/xhtml+xml"/>
  <item id="second" href="second.xhtml" media-type="application/xhtml+xml"/>
  <item id="pic" href="pictures/plate.png" media-type="image/png"/>
 </manifest>
 <spine><itemref idref="first"/><itemref idref="second"/></spine>
</package>"#;
        let first = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><body><svg:svg xmlns:svg="http://www.w3.org/2000/svg" viewBox="0 0 60 100"><svg:image xlink:href="pictures/plate.png" xmlns:xlink="http://www.w3.org/1999/xlink" width="60" height="100"/></svg:svg></body></html>"#;
        let second = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><body><p>Body text after the picture plate.</p></body></html>"#;
        let book = write_temp_epub(
            "fallback",
            &[
                ("mimetype", b"application/epub+zip".to_vec()),
                ("META-INF/container.xml", CONTAINER_XML.as_bytes().to_vec()),
                ("OEBPS/content.opf", opf.as_bytes().to_vec()),
                ("OEBPS/first.xhtml", first.as_bytes().to_vec()),
                ("OEBPS/second.xhtml", second.as_bytes().to_vec()),
                ("OEBPS/pictures/plate.png", solid_png(60, 100, [20, 150, 80])),
            ],
        );
        let epub = Epub::open(&book.path).expect("fallback-cover EPUB opens");
        assert_eq!(epub.title, "No Metadata Cover");
        assert!(epub.author.is_none());
        assert!(epub.toc().is_empty());
        let cover = epub.cover_pixmap().expect("first image-only chapter supplies the cover");
        assert_eq!((cover.w, cover.h), (60, 100));
        let scene = epub.scene(0).expect("first chapter scene");
        let imgs = image_bounds(&scene);
        assert_eq!(imgs.len(), 1, "SVG-namespaced image of the first chapter is drawn");
        let b = imgs[0];
        assert!((b.width() / b.height() - 0.6).abs() < 0.002, "aspect preserved: {b:?}");
        assert!((b.height() - (PAGE_H - 2.0 * SOLO_PAD)).abs() < 0.5, "standalone plate fills the page: {b:?}");
        assert!((b.x0 - (PAGE_W - b.x1)).abs() < 0.05 && (b.y0 - (PAGE_H - b.y1)).abs() < 0.05, "centred: {b:?}");
        assert!(epub.search("picture plate")[0].page == 1);
    }

    #[test]
    fn flow_layout_reflows_synthetic_book_and_roundtrips_anchors() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("sample.epub");
        let epub = Epub::open(&path).expect("fixture EPUB opens");
        let wide = epub.flow_layout(560.0, 520.0, 1);
        let narrow = epub.flow_layout(240.0, 360.0, 2);
        assert_eq!(wide.columns, 1);
        assert_eq!(narrow.columns, 2);
        assert_eq!(wide.rows, wide.column_count);
        assert_eq!(narrow.rows, narrow.column_count.div_ceil(2));
        assert!(wide.total_words > 500, "fixture has searchable text: {}", wide.total_words);
        assert!(narrow.column_count > wide.column_count, "narrower columns need more blocks: {} vs {}", narrow.column_count, wide.column_count);
        assert!(wide.scene(0).draws.iter().any(|d| matches!(d, Draw::Image { .. })), "cover is drawn in the first flow column");
        assert!(wide.locate_page(0).is_some());
        let mid = wide.total_words / 2;
        let pos = wide.locate_word(mid).expect("middle word has a flow position");
        assert!(pos.column < wide.column_count);
        assert!(pos.y >= 0.0 && pos.y < wide.col_h);
        assert!(pos.source_page < wide.total_source_pages);
        let anchored = wide.anchor_at(pos.column, pos.y).expect("anchor lookup");
        assert_eq!(anchored.column, pos.column);
        let again = wide.locate_word(anchored.word).expect("anchor word locatable");
        assert_eq!(again.column, anchored.column);
        assert!((again.y - anchored.y).abs() < 0.01);
        let page = wide.locate_page(pos.source_page).expect("page target");
        assert!(page.source_page >= pos.source_page.min(wide.total_source_pages - 1));
        // Scene building is lazy and thread-safe; two calls share content.
        let s1 = wide.scene(pos.column);
        let s2 = wide.scene(pos.column);
        assert_eq!(s1.draws.len(), s2.draws.len());
        assert!(wide.scene(pos.column).draws.iter().any(|d| matches!(d, Draw::Fill { .. })), "text columns contain glyph fills");
        // Font size/letter spacing changes are honoured by the flow engine.
        let mut bigger = EpubStyle::default();
        bigger.font_size = 44.0;
        bigger.letter_spacing = 0.8;
        let styled = Epub::open_styled(&path, &bigger).expect("styled fixture opens");
        let styled_flow = styled.flow_layout(560.0, 520.0, 1);
        assert!(styled_flow.total_words > 500);
        assert!(styled_flow.column_count >= wide.column_count);
    }

}
