//! Unified document model: a single image, a CBZ/ZIP comic, a folder of
//! images, a PDF or an EPUB all become a list of pages that can be rendered
//! lazily as tiles.

use crate::annotations::EpubHighlightRange;
use crate::decode::{self, ImageSource, Pyramid};
use crate::epub::{AnchorLocation, Epub, EpubStyle, EpubTextBox, FlowLayout, FLOW_PAGE_BIT};
use crate::pdf::Pdf;
use crate::raster::{Affine, Canvas, Pixmap, Rect};
use crate::search::SearchHit;
use crate::theme::RenderStyle;
use crate::toc::TocEntry;
use crate::util::{ext_lower, file_name, stem, Cache};
use crate::zip::Archive;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image,
    Comic,
    Pdf,
    Epub,
}

impl Kind {
    pub fn label(&self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Comic => "comic",
            Kind::Pdf => "PDF",
            Kind::Epub => "EPUB",
        }
    }
}

pub fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "jpg"
            | "jpeg"
            | "jpe"
            | "jfif"
            | "png"
            | "apng"
            | "webp"
            | "gif"
            | "bmp"
            | "tif"
            | "tiff"
            | "tga"
            | "dds"
            | "hdr"
            | "ico"
            | "pnm"
            | "ppm"
            | "pgm"
            | "pbm"
            | "avif"
            | "heic"
            | "heif"
            | "jxl"
    )
}

pub fn is_book_ext(ext: &str) -> bool {
    ext == "pdf" || ext == "cbz" || ext == "zip" || ext == "epub" || is_image_ext(ext)
}

fn ext_of(path: &Path) -> String {
    ext_lower(path)
}

enum Source {
    Raster(ImageSource),
    Comic { sources: Vec<ImageSource> },
    Pdf(Arc<Pdf>),
    Epub(Arc<Epub>),
}

/// A lazily decoded page pyramid, shared between the worker and the UI.
type PyramidCell = Arc<OnceLock<Option<Arc<Pyramid>>>>;

pub struct Document {
    pub title: String,
    pub author: Option<String>,
    pub kind: Kind,
    pub pages: Vec<(f32, f32)>,
    pub path: PathBuf,
    source: Source,
    sizes: Mutex<Vec<Option<(u32, u32)>>>,
    rasters: Mutex<Cache<usize, PyramidCell>>,
    /// Latest whole-screen Flow layout. Virtual tile pages with
    /// [`FLOW_PAGE_BIT`] set render columns from this layout.
    flow_layout: Mutex<Option<Arc<FlowLayout>>>,
}

impl Document {
    pub fn open(path: &Path) -> Result<Document, String> {
        Self::open_with_style(path, None)
    }

    /// Open a document. Reflowable EPUB books use `epub_style` (fonts, size
    /// and spacing); other formats ignore it.
    pub fn open_with_style(
        path: &Path,
        epub_style: Option<&EpubStyle>,
    ) -> Result<Document, String> {
        let ext = ext_of(path);
        if path.is_dir() {
            return Self::open_folder(path);
        }
        match ext.as_str() {
            "pdf" => Self::from_pdf(path),
            "epub" => Self::from_epub(path, epub_style),
            "cbz" | "zip" => Self::open_comic(path),
            other if is_image_ext(other) => Self::open_image(path),
            _ => {
                // Sniff by content before giving up.
                let head = read_head(path, 8)?;
                if head.starts_with(b"%PDF") {
                    return Self::from_pdf(path);
                }
                if head.starts_with(b"PK\x03\x04") {
                    return Self::open_comic(path);
                }
                Err(format!("unsupported file type .{ext}"))
            }
        }
    }

    fn from_pdf(path: &Path) -> Result<Document, String> {
        let pdf = Arc::new(Pdf::open(path)?);
        let count = pdf.page_count();
        let mut pages = Vec::with_capacity(count);
        for i in 0..count {
            pages.push(pdf.page_size(i).unwrap_or((612.0, 792.0)));
        }
        let title = pdf.title();
        Ok(Document {
            title,
            author: None,
            kind: Kind::Pdf,
            pages,
            path: path.to_path_buf(),
            source: Source::Pdf(pdf),
            sizes: Mutex::new(Vec::new()),
            rasters: Mutex::new(Cache::new(decode::cache_page_limit(false))),
            flow_layout: Mutex::new(None),
        })
    }

    fn from_epub(path: &Path, style: Option<&EpubStyle>) -> Result<Document, String> {
        let default_style;
        let style = match style {
            Some(s) => s,
            None => {
                default_style = EpubStyle::default();
                &default_style
            }
        };
        let epub = Arc::new(Epub::open_styled(path, style)?);
        let count = epub.page_count();
        let size = (crate::epub::PAGE_W, crate::epub::PAGE_H);
        let title = epub.title.clone();
        let author = epub.author.clone();
        Ok(Document {
            title,
            author,
            kind: Kind::Epub,
            pages: vec![size; count],
            path: path.to_path_buf(),
            source: Source::Epub(epub),
            sizes: Mutex::new(Vec::new()),
            rasters: Mutex::new(Cache::new(decode::cache_page_limit(false))),
            flow_layout: Mutex::new(None),
        })
    }

    fn open_image(path: &Path) -> Result<Document, String> {
        // Probe the size from the header so opening never waits for a decode.
        let size = probe_file(path)
            .or_else(|| {
                std::fs::read(path)
                    .ok()
                    .and_then(|b| decode::probe_size(&b))
            })
            .unwrap_or((1000, 1400));
        let (w, h) = (size.0 as f32, size.1 as f32);
        Ok(Document {
            title: stem(path),
            author: None,
            kind: Kind::Image,
            pages: vec![(w, h)],
            path: path.to_path_buf(),
            source: Source::Raster(ImageSource::File(path.to_path_buf())),
            sizes: Mutex::new(vec![Some(size)]),
            rasters: Mutex::new(Cache::new(decode::cache_page_limit(false))),
            flow_layout: Mutex::new(None),
        })
    }

    fn open_folder(path: &Path) -> Result<Document, String> {
        let mut files: Vec<PathBuf> = Vec::new();
        let entries = std::fs::read_dir(path).map_err(|e| format!("cannot read folder: {e}"))?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() && is_image_ext(&ext_of(&p)) {
                files.push(p);
            }
        }
        files.sort_by(|a, b| crate::util::natural_cmp(&file_name(a), &file_name(b)));
        if files.is_empty() {
            return Err("folder contains no images".into());
        }
        let sources: Vec<ImageSource> =
            files.iter().map(|p| ImageSource::File(p.clone())).collect();
        let fallback = probe_file(&files[0]).unwrap_or((1000, 1400));
        let count = sources.len();
        // Folders frequently mix portrait scans, covers and double spreads, so
        // every page keeps its own size instead of inheriting the first one.
        let pages: Vec<(f32, f32)> = files
            .iter()
            .map(|p| {
                let (w, h) = probe_file(p).unwrap_or(fallback);
                (w as f32, h as f32)
            })
            .collect();
        Ok(Document {
            title: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| stem(path)),
            author: None,
            kind: Kind::Comic,
            pages,
            path: path.to_path_buf(),
            source: Source::Comic { sources },
            sizes: Mutex::new(vec![None; count]),
            rasters: Mutex::new(Cache::new(decode::cache_page_limit(true))),
            flow_layout: Mutex::new(None),
        })
    }

    fn open_comic(path: &Path) -> Result<Document, String> {
        let zip = Arc::new(Archive::open(path)?);
        let zip_keep = zip.clone();
        let mut entries: Vec<usize> = Vec::new();
        for (i, e) in zip.entries.iter().enumerate() {
            if e.name.ends_with('/') {
                continue;
            }
            let base = crate::zip::base_name(&e.name);
            let ext = base.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            if is_image_ext(&ext) || ext == "avif" {
                // Skip macOS resource forks and hidden files.
                if e.name.starts_with("__MACOSX") || base.starts_with('.') {
                    continue;
                }
                entries.push(i);
            }
        }
        if entries.is_empty() {
            return Err("archive contains no images".into());
        }
        entries.sort_by(|&a, &b| {
            let na = crate::zip::base_name(&zip.entries[a].name);
            let nb = crate::zip::base_name(&zip.entries[b].name);
            crate::util::natural_cmp(na, nb)
        });
        let first = entries[0];
        let fallback = probe_entry(&zip, first).unwrap_or((1000, 1400));
        let count = entries.len();
        // Comic pages are not always the same size (covers, spreads, extras),
        // so each page gets its real pixel size for a correct aspect ratio.
        let pages: Vec<(f32, f32)> = entries
            .iter()
            .map(|&i| {
                let (w, h) = probe_entry(&zip, i).unwrap_or(fallback);
                (w as f32, h as f32)
            })
            .collect();
        let sources: Vec<ImageSource> = entries
            .iter()
            .map(|&i| ImageSource::Zip {
                archive: zip_keep.clone(),
                index: i,
            })
            .collect();
        Ok(Document {
            title: stem(path),
            author: None,
            kind: Kind::Comic,
            pages,
            path: path.to_path_buf(),
            source: Source::Comic { sources },
            sizes: Mutex::new(vec![None; count]),
            rasters: Mutex::new(Cache::new(decode::cache_page_limit(true))),
            flow_layout: Mutex::new(None),
        })
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn page_size(&self, index: usize) -> (f32, f32) {
        if index & FLOW_PAGE_BIT as usize != 0 {
            return match self.flow_layout.lock().ok().and_then(|g| g.clone()) {
                Some(layout) => (layout.col_w, layout.col_h),
                None => (560.0, 900.0),
            };
        }
        self.pages.get(index).copied().unwrap_or((1000.0, 1400.0))
    }

    /// True for reflowable EPUB documents, the only format with a Flow layout.
    pub fn supports_flow(&self) -> bool {
        matches!(self.source, Source::Epub(_))
    }

    /// Build a whole-book Flow layout using the document's current typography.
    pub fn make_flow_layout(
        &self,
        col_w: f32,
        col_h: f32,
        columns_per_row: usize,
    ) -> Option<FlowLayout> {
        match &self.source {
            Source::Epub(epub) => Some(epub.flow_layout(col_w, col_h, columns_per_row)),
            _ => None,
        }
    }

    /// Publish (or clear) the active Flow layout so worker tiles can render its
    /// columns through the normal `render_tile_styled` path.
    pub fn set_flow_layout(&self, layout: Option<Arc<FlowLayout>>) {
        if let Ok(mut guard) = self.flow_layout.lock() {
            *guard = layout;
        }
    }

    pub fn current_flow_layout(&self) -> Option<Arc<FlowLayout>> {
        self.flow_layout.lock().ok().and_then(|g| g.clone())
    }

    /// Capture a typography-independent semantic anchor token for an EPUB at
    /// page-space point `(x, y)` (fixed page units) on `page` in the current
    /// layout. Delegates to [`Epub::anchor_at_point`]. Returns `None` for
    /// non-EPUB documents and for points on pages without text or images.
    pub fn anchor_token_at_page_point(&self, page: usize, x: f32, y: f32) -> Option<String> {
        match &self.source {
            Source::Epub(epub) => epub.anchor_at_point(page, x, y),
            _ => None,
        }
    }

    /// Resolve a canonical anchor token in an EPUB's current fixed-page
    /// layout. Delegates to [`Epub::locate_anchor`]. Returns `None` for
    /// non-EPUB documents, malformed tokens and tokens not in this book.
    pub fn locate_anchor_fixed(&self, token: &str) -> Option<AnchorLocation> {
        match &self.source {
            Source::Epub(epub) => epub.locate_anchor(token),
            _ => None,
        }
    }

    /// Render one tile: `rect` is in display units, `scale` device px per unit.
    pub fn render_tile(&self, page: usize, rect: Rect, scale: f32, dw: usize, dh: usize) -> Canvas {
        self.render_tile_styled(page, rect, scale, dw, dh, RenderStyle::default())
    }

    /// Render one tile in the given theme palette. Vector/EPUB text and paper
    /// use the palette; raster pages keep their original colours.
    pub fn render_tile_styled(
        &self,
        page: usize,
        rect: Rect,
        scale: f32,
        dw: usize,
        dh: usize,
        style: RenderStyle,
    ) -> Canvas {
        if page & FLOW_PAGE_BIT as usize != 0 {
            let column = page & !(FLOW_PAGE_BIT as usize);
            if let Some(layout) = self.current_flow_layout() {
                let scene = layout.scene(column);
                return scene.render_with_style(&Affine::IDENTITY, rect, scale, dw, dh, style);
            }
            return Canvas::new(dw, dh, style.paper_rgba());
        }
        match &self.source {
            Source::Pdf(pdf) => match pdf.scene(page) {
                Ok(scene) => scene.render_with_style(
                    &pdf.geometry(page)
                        .map(|(_, m)| m)
                        .unwrap_or(Affine::IDENTITY),
                    rect,
                    scale,
                    dw,
                    dh,
                    style,
                ),
                Err(_) => Canvas::new(dw, dh, style.paper_rgba()),
            },
            Source::Epub(epub) => match epub.scene(page) {
                Ok(scene) => scene.render_with_style(&Affine::IDENTITY, rect, scale, dw, dh, style),
                Err(_) => Canvas::new(dw, dh, style.paper_rgba()),
            },
            Source::Raster(source) => self.render_raster(0, source, rect, scale, dw, dh),
            Source::Comic { sources, .. } => match sources.get(page) {
                Some(source) => self.render_raster(page, source, rect, scale, dw, dh),
                None => Canvas::new(dw, dh, style.paper_rgba()),
            },
        }
    }

    fn render_raster(
        &self,
        page: usize,
        source: &ImageSource,
        rect: Rect,
        scale: f32,
        dw: usize,
        dh: usize,
    ) -> Canvas {
        let pyramid = self.pyramid(page, source);
        let mut canvas = Canvas::new(dw, dh, [255, 255, 255, 255]);
        if let Some(p) = pyramid {
            p.sample_into(&mut canvas, rect, scale);
            if let Ok(mut sizes) = self.sizes.lock() {
                if let Some(slot) = sizes.get_mut(page) {
                    *slot = Some((p.w, p.h));
                }
            }
        }
        canvas
    }

    /// Load (once) the decoded pyramid for a raster page.
    pub fn pyramid(&self, page: usize, source: &ImageSource) -> Option<Arc<Pyramid>> {
        let cell = {
            let mut guard = match self.rasters.lock() {
                Ok(g) => g,
                Err(_) => return None,
            };
            match guard.get(&page) {
                Some(c) => c.clone(),
                None => {
                    let cell = Arc::new(OnceLock::new());
                    guard.insert(page, cell.clone());
                    cell
                }
            }
        };
        cell.get_or_init(|| decode::open_pyramid(source).ok())
            .clone()
    }

    /// Real pixel size of a raster page once it has been decoded.
    pub fn raster_size(&self, page: usize) -> Option<(u32, u32)> {
        if let Ok(sizes) = self.sizes.lock() {
            if let Some(Some(s)) = sizes.get(page) {
                return Some(*s);
            }
        }
        None
    }

    /// Table of contents when the format provides one. EPUB maps headings to
    /// laid-out pages; PDF reads its outline tree. Images/comics have none.
    pub fn toc(&self) -> Vec<TocEntry> {
        match &self.source {
            Source::Epub(epub) => epub.toc(),
            Source::Pdf(pdf) => pdf.toc(),
            _ => Vec::new(),
        }
    }

    /// Full-text search for formats with extractable text (EPUB and PDF).
    /// Hits are in display page coordinates; image-only formats return none.
    pub fn search(&self, query: &str) -> Vec<SearchHit> {
        if query.trim().is_empty() {
            return Vec::new();
        }
        match &self.source {
            Source::Epub(epub) => epub.search(query),
            Source::Pdf(pdf) => pdf.search(query),
            _ => Vec::new(),
        }
    }

    pub fn supports_search(&self) -> bool {
        matches!(self.source, Source::Epub(_) | Source::Pdf(_))
    }

    /// True for documents whose text can be selected with the mouse.
    pub fn supports_text_selection(&self) -> bool {
        matches!(self.kind, Kind::Pdf | Kind::Epub)
    }

    /// Ordered, selectable words with page-space geometry for a PDF page.
    /// Empty for other formats and pages without extractable text.
    pub fn pdf_words(&self, page: usize) -> Vec<crate::pdf::PdfWord> {
        match &self.source {
            Source::Pdf(pdf) => pdf.words(page),
            _ => Vec::new(),
        }
    }

    /// Laid-out EPUB word boxes for one fixed page or Flow column (`page`
    /// carries [`FLOW_PAGE_BIT`] for virtual Flow pages). Empty for other
    /// formats, image-only pages and before a Flow layout exists.
    pub fn epub_text_boxes(&self, page: usize) -> Vec<EpubTextBox> {
        if page & FLOW_PAGE_BIT as usize != 0 {
            let column = page & !(FLOW_PAGE_BIT as usize);
            return self
                .current_flow_layout()
                .map(|layout| layout.text_boxes(column))
                .unwrap_or_default();
        }
        match &self.source {
            Source::Epub(epub) => epub.text_boxes_on_page(page),
            _ => Vec::new(),
        }
    }

    /// Merged visual rectangles in page/column units for an EPUB semantic
    /// canonical range on one fixed page or Flow column.
    pub fn epub_range_rects(&self, page: usize, range: &EpubHighlightRange) -> Vec<[f32; 4]> {
        if page & FLOW_PAGE_BIT as usize != 0 {
            let column = page & !(FLOW_PAGE_BIT as usize);
            return self
                .current_flow_layout()
                .map(|layout| layout.range_rects(column, range))
                .unwrap_or_default();
        }
        match &self.source {
            Source::Epub(epub) => epub.range_rects_on_page(page, range),
            _ => Vec::new(),
        }
    }

    /// Logical clipboard text for canonical EPUB words `start..=end`.
    pub fn epub_copy_text(&self, start_word: u32, end_word: u32) -> String {
        match &self.source {
            Source::Epub(epub) => epub.canonical_text(start_word, end_word),
            _ => String::new(),
        }
    }

    /// Number of typography-independent canonical words in an EPUB (0 otherwise).
    #[allow(dead_code)]
    pub fn epub_canonical_word_count(&self) -> u32 {
        match &self.source {
            Source::Epub(epub) => epub.canonical_word_count(),
            _ => 0,
        }
    }

    /// A small preview image for library cards (premultiplied RGBA), never
    /// larger than `max_w` x `max_h`, preserving aspect ratio. EPUB uses its
    /// declared cover image; other formats render page 1 at thumbnail size.
    pub fn cover_pixmap(&self, max_w: u32, max_h: u32) -> Option<Pixmap> {
        let max_w = max_w.max(1);
        let max_h = max_h.max(1);
        if let Source::Epub(epub) = &self.source {
            if let Some(pm) = epub.cover_pixmap() {
                let (w, h) = (pm.w as u32, pm.h as u32);
                if w > 0 && h > 0 {
                    let scale = (max_w as f32 / w as f32)
                        .min(max_h as f32 / h as f32)
                        .min(1.0);
                    let nw = ((w as f32 * scale).round() as u32).max(1);
                    let nh = ((h as f32 * scale).round() as u32).max(1);
                    return Some(if nw == w && nh == h {
                        (*pm).clone()
                    } else {
                        decode::resize((*pm).clone(), nw, nh)
                    });
                }
            }
        }
        if self.page_count() == 0 {
            return None;
        }
        let (pw, ph) = self.page_size(0);
        if pw <= 0.0 || ph <= 0.0 {
            return None;
        }
        let scale = (max_w as f32 / pw).min(max_h as f32 / ph);
        let dw = ((pw * scale).round() as usize).clamp(1, max_w as usize);
        let dh = ((ph * scale).round() as usize).clamp(1, max_h as usize);
        let canvas = self.render_tile_styled(
            0,
            Rect::new(0.0, 0.0, pw, ph),
            scale,
            dw,
            dh,
            RenderStyle::default(),
        );
        Some(Pixmap {
            w: canvas.w,
            h: canvas.h,
            px: canvas.px,
        })
    }
}

/// Probe an image file's pixel size from its header. Files are read in two
/// small steps so opening a folder of large scans stays quick.
fn probe_file(path: &Path) -> Option<(u32, u32)> {
    for limit in [4 << 10, 64 << 10, 1 << 20] {
        let head = read_head(path, limit).ok()?;
        if let Some(size) = decode::probe_size(&head) {
            return Some(size);
        }
        if head.len() < limit {
            break;
        }
    }
    None
}

/// Same as `probe_file`, but for a page inside a zip archive.
fn probe_entry(zip: &Archive, index: usize) -> Option<(u32, u32)> {
    for limit in [4 << 10, 64 << 10, 1 << 20] {
        let head = zip.read_head(index, limit).ok()?;
        if let Some(size) = decode::probe_size(&head) {
            return Some(size);
        }
        if head.len() < limit {
            break;
        }
    }
    zip.read(index).ok().and_then(|b| decode::probe_size(&b))
}

fn read_head(path: &Path, n: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut f =
        std::fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut buf = vec![0u8; n];
    let read = f.read(&mut buf).map_err(|e| e.to_string())?;
    buf.truncate(read);
    Ok(buf)
}
