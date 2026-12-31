//! Ketab reader shell.
//!
//! The viewer keeps three closely related reading layouts: a zoomable single
//! page, a continuous vertical column, and an optional multi-page grid (1..8
//! pages) with independently zoomable panes. Page content is rasterized by
//! the worker pool into cached tiles. A zoom gesture only changes the on-screen
//! transform of already cached tiles; sharper tiles for the new scale are
//! requested after a short settle delay, so zooming never blanks or flashes.

use crate::annotations::{
    doc_key as annotations_key, AnnotationStore, EpubHighlightRange, HighlightAnchor, MarkContext,
    PdfHighlightRect, SavedTypography,
};
use crate::book::{is_book_ext, Document};
use crate::controls::{self, Scrubber};
use crate::doc_panel::{DocJump, DocPanelUi, JumpKind, PanelTab};
use crate::epub::{EpubStyle, EpubTextBox, FlowLayout, FlowPos, FLOW_PAGE_BIT};
use crate::font_download::{DownloadEvent, FontDownloads, StartOutcome};
use crate::fonts::{self, ResolvedFonts};
use crate::highlighter::{self, HighlighterUi};
use crate::library::Library;
use crate::library_ui::{LibraryAction, LibraryUi};
use crate::prefs_ui::{PrefsAction, PrefsUi};
use crate::raster;
use crate::search::SearchHit;
use crate::settings::{self, AppSettings, FontSettings, PerformanceMode};
use crate::text_settings::{TextSettingsOutcome, TextSettingsUi};
use crate::theme::{self, mix_rgb, RenderStyle, ThemeColors};
use crate::tiles::{self, Pool, TileKey};
use crate::toc::TocEntry;
use crate::ui_kit::{self, Icon};
use crate::view_state::{ViewState, MAX_ZOOM, MIN_ZOOM};
use eframe::egui;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SCROLL_GAP: f32 = 18.0;
const MAX_PANE_MULT: f32 = 32.0;
const ZOOM_SETTLE_MS: u64 = 110;
const TILE_SETTLE: Duration = Duration::from_millis(ZOOM_SETTLE_MS);
/// Quiet period before a changed PDF zoom is written to `view_state.json`.
/// Wheel and pinch gestures produce many small zoom steps; only the value the
/// reader settles on needs to reach the disk.
const ZOOM_SAVE_DEBOUNCE: Duration = Duration::from_millis(400);
const MESSAGE_SECONDS: u64 = 6;
// Whole-screen Flow mode geometry, in screen points where noted.
/// Default physical type size for single-column continuous Flow matches a
/// fixed EPUB page fitted to the window; multi-column layouts keep the
/// smaller default so each parallel column remains a readable measure.
const FLOW_DEFAULT_ZOOM_SINGLE: f32 = 1.15;
const FLOW_DEFAULT_ZOOM_MULTI: f32 = 0.8;
/// Absolute lower bound for the fitted Flow baseline. It is tiny on purpose:
/// in a very narrow viewer (for example the minimum window with the document
/// sidebar open) five to eight parallel columns must still fit the viewport
/// instead of clipping the rightmost columns. Normal windows use the much
/// larger comfortable fit defaults and readable-width cap.
const FLOW_MIN_ZOOM: f32 = 0.01;
const FLOW_SIDE_PAD: f32 = 26.0;
const FLOW_TOP_PAD: f32 = 20.0;
const FLOW_GUTTER: f32 = 28.0;
const FLOW_ROW_GAP: f32 = 24.0;
/// Smallest structural separations reached at 100% Flow width freedom.
const FLOW_MIN_GUTTER: f32 = 8.0;
const FLOW_MIN_ROW_GAP: f32 = 8.0;
const FLOW_MIN_COL_W: f32 = 160.0;
const FLOW_MAX_COL_W: f32 = 1100.0;
const FLOW_FULL_COL_W: f32 = 20_000.0;
const FLOW_ANCHOR_FRAC: f32 = 0.32;
/// Mouse-wheel travel (egui raw scroll points) that turns one paged Flow view.
const FLOW_WHEEL_TURN: f32 = 24.0;
/// Camera magnification limits relative to the fitted layout scale. These are
/// deliberately independent of viewport size and column count: every Flow
/// layout can be magnified until the camera limits, including eight columns.
const FLOW_MIN_MAGNIFICATION: f32 = 0.25;
const FLOW_MAX_MAGNIFICATION: f32 = 16.0;
/// A column sliver narrower than this is not treated as the reading column
/// while panning parallel Flow.
const FLOW_READABLE_COL_WIDTH: f32 = 24.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fit {
    Free,
    Page,
    Width,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AppMode {
    Reader,
    Library,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EffPerf {
    Low,
    Balanced,
    High,
}

/// Tracks the crisp render scale of one zoomable view.
///
/// `settled_q` is the scale tiles are currently rendered at. While a zoom is
/// in progress the old scale keeps being drawn (stretched to the live zoom),
/// and only after `TILE_SETTLE` of quiet does `settled_q` move to `desired`.
#[derive(Clone, Copy, Debug, Default)]
struct ScaleSlot {
    settled_q: u32,
    pending_since: Option<Instant>,
}

impl ScaleSlot {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn note_interaction(&mut self, ctx: &egui::Context) {
        self.pending_since = Some(Instant::now());
        ctx.request_repaint_after(TILE_SETTLE + Duration::from_millis(20));
    }

    /// Returns `(paint_q, allow_new_requests, switched_to_new_q)`.
    fn settle(&mut self, desired_q: u32, now: Instant, ctx: &egui::Context) -> (u32, bool, bool) {
        let desired_q = desired_q.max(1);
        if self.settled_q == 0 {
            self.settled_q = desired_q;
            self.pending_since = None;
            return (desired_q, true, true);
        }
        if self.settled_q == desired_q {
            self.pending_since = None;
            return (desired_q, true, false);
        }
        let since = match self.pending_since {
            Some(t) => t,
            None => {
                self.pending_since = Some(now);
                now
            }
        };
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= TILE_SETTLE {
            self.settled_q = desired_q;
            self.pending_since = None;
            (desired_q, true, true)
        } else {
            ctx.request_repaint_after(TILE_SETTLE - elapsed);
            (self.settled_q, false, false)
        }
    }
}

struct TileEntry {
    tex: egui::TextureHandle,
    used: u64,
}

struct Browser {
    dir: PathBuf,
    entries: Vec<(PathBuf, bool, u64)>,
    path_text: String,
    error: Option<String>,
    show_all: bool,
    needs_refresh: bool,
}

impl Browser {
    fn new(dir: PathBuf) -> Self {
        let mut b = Self {
            path_text: dir.display().to_string(),
            dir,
            entries: Vec::new(),
            error: None,
            show_all: false,
            needs_refresh: true,
        };
        b.refresh();
        b
    }

    fn refresh(&mut self) {
        self.needs_refresh = false;
        self.entries.clear();
        let read = std::fs::read_dir(&self.dir);
        let mut it = match read {
            Ok(it) => {
                self.error = None;
                it
            }
            Err(e) => {
                self.error = Some(format!("cannot open {}: {e}", self.dir.display()));
                return;
            }
        };
        let mut out: Vec<(PathBuf, bool, u64)> = Vec::new();
        while let Some(Ok(entry)) = it.next() {
            let path = entry.path();
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let is_dir = meta.is_dir();
            if !is_dir && !self.show_all && !is_book_ext(&crate::util::ext_lower(&path)) {
                continue;
            }
            if !is_dir && !self.show_all && crate::util::file_name(&path).starts_with('.') {
                continue;
            }
            let size = if is_dir { 0 } else { meta.len() };
            out.push((path, is_dir, size));
        }
        self.entries = out;
        self.entries.sort_by(|a, b| {
            let an = crate::util::file_name(&a.0);
            let bn = crate::util::file_name(&b.0);
            b.1.cmp(&a.1)
                .then_with(|| crate::util::natural_cmp(&an, &bn))
        });
    }
}

#[derive(Clone)]
struct GridLayout {
    batch_start: usize,
    cells: Vec<egui::Rect>,
    /// Per-cell fit scale, page units -> screen points.
    base: Vec<f32>,
}

/// Geometry-independent camera and semantic cursor for the active Flow layout.
///
/// The layout is always built for `fit_zoom`: the comfortable scale at which
/// its columns fill the viewport. Zooming only changes `self.zoom` and the
/// camera, never this layout. `camera_x`/`camera_y` are the top-left of the
/// visible region in layout units. For paged Flow (columns > 1), the camera is
/// local to the active spread `row`; for single-column Flow it is the top-left
/// of the continuous vertical strip.
struct FlowState {
    layout: Arc<FlowLayout>,
    fit_zoom: f32,
    columns: usize,
    view_width: f32,
    view_height: f32,
    /// Flow line-width freedom (0..=100) baked into this layout. 0 is the
    /// classic comfortable Flow; higher values thin outer margins and internal
    /// gutters and relax the readable width cap. Parallel columns merge as the
    /// width freedom rises, reaching one full-page column at 100.
    flow_width: u8,
    camera_x: f32,
    camera_y: f32,
    /// Active spread for paged Flow; zero for single-column continuous Flow.
    row: usize,
    /// Logical reading position. Only reading movements replace this; zooming
    /// magnifies around a screen focal point without changing page or anchor.
    cursor: Option<FlowCursor>,
}

#[derive(Clone, Debug, PartialEq)]
struct FlowCursor {
    /// Canonical typography-independent token: `w:<word>:<offset>` or
    /// `i:<image>`. It survives layout rebuilds and resolves image-only blocks.
    token: String,
    /// Position in the current layout (global column, block and source page).
    pos: FlowPos,
}

/// Flow width freedom as a 0..=1 fraction (0 = classic Flow, 1 = full page).
fn flow_width_fraction(width: u8) -> f32 {
    width.clamp(0, 100) as f32 / 100.0
}

/// Outer margin scale: 0% width keeps the classic margins, 100% removes them.
fn flow_pad_fraction(width: u8) -> f32 {
    1.0 - flow_width_fraction(width)
}

/// Layout-unit outer margin on the left/right.
fn flow_pad_x_units(width: u8, fit_zoom: f32) -> f32 {
    FLOW_SIDE_PAD * flow_pad_fraction(width) / fit_zoom.max(1e-5)
}

/// Layout-unit outer margin on the top/bottom.
fn flow_pad_y_units(width: u8, fit_zoom: f32) -> f32 {
    FLOW_TOP_PAD * flow_pad_fraction(width) / fit_zoom.max(1e-5)
}

/// Screen-point horizontal gap between parallel columns at this width freedom.
fn flow_gutter_for(width: u8) -> f32 {
    FLOW_GUTTER + (FLOW_MIN_GUTTER - FLOW_GUTTER) * flow_width_fraction(width)
}

/// Screen-point vertical gap between consecutive single-column Flow rows.
fn flow_row_gap_for(width: u8) -> f32 {
    FLOW_ROW_GAP + (FLOW_MIN_ROW_GAP - FLOW_ROW_GAP) * flow_width_fraction(width)
}

/// Parallel columns actually used per row for the columns dial and width
/// freedom. At 0% width this is exactly the dial. As width freedom grows each
/// step trades parallel columns for longer lines, reaching one full-page
/// column at 100%.
fn flow_effective_columns(columns: usize, width: u8) -> usize {
    let n = columns.clamp(1, 8);
    let f = flow_width_fraction(width);
    if f <= 0.0 || n <= 1 {
        return n;
    }
    ((n as f32 * (1.0 - f)).round() as usize).clamp(1, n)
}

/// Clamp one camera axis. When the content (including its scaled outer
/// padding) is smaller than the viewport the limits cross; paged layouts and
/// horizontal axes centre, while the single continuous strip stays top-aligned.
fn flow_clamp_axis(value: f32, min: f32, max: f32, top_align_when_free: bool) -> f32 {
    if max < min {
        if top_align_when_free {
            min
        } else {
            (min + max) * 0.5
        }
    } else if value.is_finite() {
        value.clamp(min, max)
    } else {
        min
    }
}

/// Camera limits in layout units at physical `zoom`: `(min_x, max_x, min_y,
/// max_y)`. For paged Flow y is local to the active spread.
fn flow_camera_limits(
    layout: &FlowLayout,
    fit_zoom: f32,
    flow_width: u8,
    view: egui::Rect,
    zoom: f32,
) -> (f32, f32, f32, f32) {
    let z = zoom.max(1e-5);
    let fit = fit_zoom.max(1e-5);
    let n = layout.columns.max(1);
    let pad_x = flow_pad_x_units(flow_width, fit);
    let pad_y = flow_pad_y_units(flow_width, fit);
    let gap_x = flow_gutter_for(flow_width) / fit;
    let gap_y = flow_row_gap_for(flow_width) / fit;
    let grid_w = n as f32 * layout.col_w + n.saturating_sub(1) as f32 * gap_x;
    let vw = (view.width() / z).max(0.0);
    let vh = (view.height() / z).max(0.0);
    let min_x = -pad_x;
    let max_x = grid_w + pad_x - vw;
    let (min_y, max_y) = if n > 1 {
        (-pad_y, layout.col_h + pad_y - vh)
    } else {
        let rows = layout.rows.max(1) as f32;
        let content_h = rows * layout.col_h + (rows - 1.0) * gap_y;
        (-pad_y, content_h + pad_y - vh)
    };
    (min_x, max_x, min_y, max_y)
}

/// Clamp a proposed camera position at `zoom`, using the layout's fitted frame.
fn flow_clamp_camera(
    layout: &FlowLayout,
    fit_zoom: f32,
    flow_width: u8,
    view: egui::Rect,
    zoom: f32,
    x: f32,
    y: f32,
) -> (f32, f32) {
    let (min_x, max_x, min_y, max_y) = flow_camera_limits(layout, fit_zoom, flow_width, view, zoom);
    let cx = flow_clamp_axis(x, min_x, max_x, false);
    let cy = flow_clamp_axis(y, min_y, max_y, layout.columns <= 1);
    (cx, cy)
}

/// Fitted/top-left home camera at the current magnification. At fit this is
/// the centred whole spread; magnified it is the top-left reading corner.
fn flow_home_camera(
    layout: &FlowLayout,
    fit_zoom: f32,
    flow_width: u8,
    view: egui::Rect,
    zoom: f32,
) -> (f32, f32) {
    let fit = fit_zoom.max(1e-5);
    let pad_x = flow_pad_x_units(flow_width, fit);
    let pad_y = flow_pad_y_units(flow_width, fit);
    flow_clamp_camera(layout, fit_zoom, flow_width, view, zoom, -pad_x, -pad_y)
}

/// Camera and spread row that put layout position `pos` under the reading
/// focus line (or optional `target_y`). At fit the whole spread stays home;
/// when magnified horizontally the target column becomes the left reading
/// column, and vertically its block sits near the focus line.
fn flow_camera_for_pos(
    layout: &FlowLayout,
    fit_zoom: f32,
    flow_width: u8,
    view: egui::Rect,
    zoom: f32,
    pos: FlowPos,
    target_y: Option<f32>,
) -> (usize, f32, f32) {
    let z = zoom.max(1e-5);
    let fit = fit_zoom.max(1e-5);
    let n = layout.columns.max(1);
    let row = (pos.column / n).min(layout.rows.saturating_sub(1));
    let col = pos.column % n;
    let pad_x = flow_pad_x_units(flow_width, fit);
    let gap_x = flow_gutter_for(flow_width) / fit;
    let gap_y = flow_row_gap_for(flow_width) / fit;
    let grid_w = n as f32 * layout.col_w + n.saturating_sub(1) as f32 * gap_x;
    let anchor_y = target_y.unwrap_or(view.min.y + view.height() * FLOW_ANCHOR_FRAC);
    let world_y = if n > 1 {
        pos.y
    } else {
        row as f32 * (layout.col_h + gap_y) + pos.y
    };
    let proposed_y = world_y - (anchor_y - view.min.y) / z;
    let proposed_x = if n > 1 {
        if grid_w * z <= view.width() + 0.01 {
            -pad_x
        } else {
            col as f32 * (layout.col_w + gap_x) - pad_x
        }
    } else {
        -pad_x
    };
    let (x, y) = flow_clamp_camera(
        layout, fit_zoom, flow_width, view, z, proposed_x, proposed_y,
    );
    (row, x, y)
}

#[derive(Clone, Debug)]
struct PagePane {
    page: usize,
    /// Whole page rectangle on screen (logical points); may extend past `clip`.
    screen: egui::Rect,
    /// Visible clip rectangle: the viewport for single/scroll, the cell for the grid.
    clip: egui::Rect,
    /// Screen points per page unit (already includes the per-pane zoom).
    zoom: f32,
    selected: bool,
}

struct LayerTile {
    key: TileKey,
    screen: egui::Rect,
    missing: Option<raster::Rect>,
}

/// Text selected with the mouse on one PDF page. Word indices refer to the
/// page's cached ordered words; rectangles are normalized to the page so they
/// paint at every zoom and can become persistent highlight anchors directly.
#[derive(Clone, Debug, PartialEq)]
struct PdfSelection {
    page: usize,
    start_word: usize,
    end_word: usize,
    text: String,
    rects: Vec<[f32; 4]>,
}

/// Semantic text selection in a reflowable EPUB. Only canonical word ordinals
/// are stored; rectangles are resolved from whichever fixed page or Flow
/// column is being painted, so selection and highlights never depend on font
/// metrics or on where line breaks happened.
#[derive(Clone, Debug, PartialEq)]
struct EpubSelection {
    start_word: u32,
    end_word: u32,
    text: String,
}

/// The active text selection, in logical reading order.
#[derive(Clone, Debug, PartialEq)]
enum Selection {
    Pdf(PdfSelection),
    Epub(EpubSelection),
}

impl Selection {
    fn text(&self) -> &str {
        match self {
            Selection::Pdf(sel) => &sel.text,
            Selection::Epub(sel) => &sel.text,
        }
    }
}

/// What the pointer is selecting while the primary button is held.
#[derive(Clone, Debug)]
enum SelectionDrag {
    Pdf {
        page: usize,
        anchor_word: usize,
        pane: PagePane,
    },
    Epub {
        anchor_word: u32,
    },
}

/// Nearest PDF word to a screen point, measured against its painted glyph
/// boxes. The squared distance is in screen points squared.
fn pdf_word_near(
    words: &[crate::pdf::PdfWord],
    pane: &PagePane,
    pw: f32,
    ph: f32,
    pos: egui::Pos2,
) -> Option<(usize, f32)> {
    if pw <= 0.0 || ph <= 0.0 || pane.screen.width() <= 0.0 || pane.screen.height() <= 0.0 {
        return None;
    }
    let sx = pane.screen.width() / pw;
    let sy = pane.screen.height() / ph;
    let mut best: Option<(usize, f32)> = None;
    for (i, word) in words.iter().enumerate() {
        let mut d2 = f32::INFINITY;
        for r in &word.rects {
            let x0 = pane.screen.min.x + r[0] * sx;
            let x1 = pane.screen.min.x + r[2] * sx;
            let y0 = pane.screen.min.y + r[1] * sy;
            let y1 = pane.screen.min.y + r[3] * sy;
            let dx = if pos.x < x0 {
                x0 - pos.x
            } else if pos.x > x1 {
                pos.x - x1
            } else {
                0.0
            };
            let dy = if pos.y < y0 {
                y0 - pos.y
            } else if pos.y > y1 {
                pos.y - y1
            } else {
                0.0
            };
            d2 = d2.min(dx * dx + dy * dy);
        }
        if d2.is_finite() && best.map_or(true, |(_, bd)| d2 < bd) {
            best = Some((i, d2));
        }
    }
    best
}

/// Nearest EPUB word piece to a screen point, measured against its visual
/// word box. Returns the canonical source-word ordinal and squared distance in
/// screen points squared.
fn epub_word_near(
    boxes: &[EpubTextBox],
    pane: &PagePane,
    cw: f32,
    ch: f32,
    pos: egui::Pos2,
) -> Option<(u32, f32)> {
    if cw <= 0.0 || ch <= 0.0 || pane.screen.width() <= 0.0 || pane.screen.height() <= 0.0 {
        return None;
    }
    let sx = pane.screen.width() / cw;
    let sy = pane.screen.height() / ch;
    let mut best: Option<(u32, f32)> = None;
    for b in boxes {
        let r = b.rect;
        let x0 = pane.screen.min.x + r[0] * sx;
        let x1 = pane.screen.min.x + r[2] * sx;
        let y0 = pane.screen.min.y + r[1] * sy;
        let y1 = pane.screen.min.y + r[3] * sy;
        let dx = if pos.x < x0 {
            x0 - pos.x
        } else if pos.x > x1 {
            pos.x - x1
        } else {
            0.0
        };
        let dy = if pos.y < y0 {
            y0 - pos.y
        } else if pos.y > y1 {
            pos.y - y1
        } else {
            0.0
        };
        let d2 = dx * dx + dy * dy;
        if d2.is_finite() && best.map_or(true, |(_, bd)| d2 < bd) {
            best = Some((b.canon, d2));
        }
    }
    best
}

/// Coherent clipboard text for a contiguous run of PDF words. Words on the
/// same or wrapped lines are separated by one space; a word hyphenated across
/// a line break (`exam-` / `ple`) is rejoined when the continuation is
/// lowercase. No page headers, glyph IDs or stray layout padding leak in.
fn pdf_selection_text(words: &[crate::pdf::PdfWord], start: usize, end: usize) -> String {
    if words.is_empty() || start > end || end >= words.len() {
        return String::new();
    }
    let mut out = String::new();
    let mut prev_line: Option<usize> = None;
    for word in &words[start..=end] {
        if let Some(line) = prev_line {
            let next = word.text.chars().next();
            if line != word.line
                && out.ends_with('-')
                && next.is_some_and(|c| c.is_ascii_lowercase())
            {
                out.pop();
            } else {
                out.push(' ');
            }
        }
        out.push_str(word.text.trim());
        prev_line = Some(word.line);
    }
    out
}

/// One normalized rectangle per touched line. Combining all selected words on
/// a line gives a clean continuous wash that also covers the word gaps,
/// instead of a row of disconnected boxes.
fn pdf_selection_rects(
    words: &[crate::pdf::PdfWord],
    start: usize,
    end: usize,
    pw: f32,
    ph: f32,
) -> Vec<[f32; 4]> {
    if words.is_empty() || start > end || end >= words.len() || pw <= 0.0 || ph <= 0.0 {
        return Vec::new();
    }
    let mut lines: BTreeMap<usize, [f32; 4]> = BTreeMap::new();
    for word in &words[start..=end] {
        for r in &word.rects {
            lines
                .entry(word.line)
                .and_modify(|b| {
                    b[0] = b[0].min(r[0]);
                    b[1] = b[1].min(r[1]);
                    b[2] = b[2].max(r[2]);
                    b[3] = b[3].max(r[3]);
                })
                .or_insert(*r);
        }
    }
    lines
        .into_values()
        .filter_map(|b| {
            let x0 = (b[0] / pw).clamp(0.0, 1.0);
            let y0 = (b[1] / ph).clamp(0.0, 1.0);
            let x1 = (b[2] / pw).clamp(0.0, 1.0);
            let y1 = (b[3] / ph).clamp(0.0, 1.0);
            (x1 > x0 && y1 > y0 && x1.is_finite() && y1.is_finite()).then_some([x0, y0, x1, y1])
        })
        .collect()
}

pub struct Ketab {
    doc: Option<Arc<Document>>,
    page: usize,
    // Single/scroll zoom state.
    zoom: f32,
    center: egui::Vec2,
    fit: Fit,
    view_size: egui::Vec2,
    // Multi-page state (one entry per visible pane).
    pane_zoom: [f32; 8],
    pane_center: [egui::Vec2; 8],
    pane_slots: [ScaleSlot; 8],
    multi_drag_pane: Option<usize>,
    last_grid: Option<GridLayout>,
    // Tiles.
    pool: Pool,
    tiles: HashMap<TileKey, TileEntry>,
    epoch: u64,
    tick: u64,
    slot: ScaleSlot,
    tile_limit: usize,
    tile_keep: usize,
    // Chrome.
    error: Option<String>,
    browser: Browser,
    show_browser: bool,
    show_help: bool,
    show_settings: bool,
    message: String,
    message_until: Option<Instant>,
    started: Instant,
    frames: u32,
    fps: f32,
    view_rect: egui::Rect,
    /// Bottom of the title/toolbar/search panels in logical points, measured
    /// on the final layout pass so floating palettes sit just below them.
    top_ui_bottom: f32,
    /// Full reader-window width in logical points, independent of the
    /// document sidebar. Scroll Fit::Width uses this so opening Contents or
    /// Notes never changes the fit zoom (Reset gives the same percentage
    /// whether the sidebar is open or closed).
    stable_reader_width: f32,
    fit_window: bool,
    title_shown: String,
    // Continuous scroll state.
    scroll: bool,
    scroll_y: f32,
    page_tops: Vec<f32>,
    pending_scroll_page: Option<usize>,
    // Whole-screen Flow reading mode (reflowable EPUB only).
    flow: bool,
    flow_state: Option<FlowState>,
    /// Accumulated wheel delta for paged Flow with 2..=8 parallel columns.
    flow_wheel_accum: f32,
    /// False while Flow zoom tracks the comfortable per-column-count default;
    /// becomes true after the reader explicitly zooms.
    flow_zoom_custom: bool,
    // Compact chrome / floating panels.
    top_collapsed: bool,
    /// Primary-drag tool: false (default) selects text, true moves the page.
    /// Holding Ctrl/Command always pans temporarily without changing this.
    pan_mode: bool,
    /// Active mouse selection and the gesture that created it.
    selection: Option<Selection>,
    selection_drag: Option<SelectionDrag>,
    /// True while the current primary drag gesture is panning, so releasing
    /// Ctrl halfway through a drag cannot switch gestures mid-stream.
    drag_pan: bool,
    /// Cached ordered words for the PDF page currently being read.
    pdf_words_cache: Option<(usize, Arc<Vec<crate::pdf::PdfWord>>)>,
    /// Persistent highlight under a right-click, if any.
    context_highlight: Option<u64>,
    show_highlighter: bool,
    highlighter: HighlighterUi,
    show_text_settings: bool,
    text_settings_ui: TextSettingsUi,
    text_status: Option<String>,
    // Settings and services.
    settings: AppSettings,
    settings_dirty: bool,
    settings_changed_at: Option<Instant>,
    applied_theme: Option<ThemeColors>,
    applied_style: RenderStyle,
    effective_perf: EffPerf,
    fonts: ResolvedFonts,
    font_label: String,
    font_status: Option<String>,
    /// Optional downloadable reading fonts: detached worker channel, progress
    /// and the last family the user asked to use once its download succeeds.
    font_downloads: FontDownloads,
    pending_font_select: Option<String>,
    tracked_font_download: Option<String>,
    epub_style: EpubStyle,
    typography_dirty_since: Option<Instant>,
    data_dir: PathBuf,
    prefs_ui: PrefsUi,
    // Search.
    show_search: bool,
    search_query: String,
    search_for: String,
    search_hits: Vec<SearchHit>,
    search_index: usize,
    search_focus: bool,
    // Per-document contents, notes and bookmarks.
    annotations: AnnotationStore,
    doc_key: String,
    // Remembered per-PDF single-page zoom (see `crate::view_state`).
    view_state: ViewState,
    pdf_zoom_dirty: bool,
    pdf_zoom_changed_at: Option<Instant>,
    /// A freshly opened/restored single-page PDF at a fixed zoom should start
    /// at the top of its page (with breathing room) once the real viewport is
    /// known, instead of centring a page taller than the window and hiding its
    /// opening lines. Consumed by the first viewer frame.
    pdf_open_at_top: bool,
    /// Viewport size used by the previous alignment pass. A pending window
    /// shrink lands one frame later, so alignment stays armed until the view
    /// has been stable for one full pass.
    pdf_open_top_view: Option<egui::Vec2>,
    doc_panel: DocPanelUi,
    toc: Vec<TocEntry>,
    // Scrubber & page navigation overlay.
    scrubber: Scrubber,
    scrubber_progress: f32,
    // Library.
    mode: AppMode,
    library: Option<Library>,
    library_ui: LibraryUi,
    current_book_id: Option<String>,
    progress_dirty: bool,
    progress_changed_at: Option<Instant>,
}

// ---------------------------------------------------------------------------
// Construction and persistence
// ---------------------------------------------------------------------------

impl Ketab {
    pub fn new(initial: Option<PathBuf>) -> Self {
        let mut settings = AppSettings::load();
        // --safe-mode / KETAB_SAFE_MODE uses the low-memory render profile for
        // old PCs. Not persisted unless the user changes a setting themselves.
        if std::env::var_os("KETAB_SAFE_MODE").is_some() {
            settings.performance = PerformanceMode::LowMemory;
        }
        let data_dir = settings::data_dir();
        Self::with_settings_and_dir(initial, settings, data_dir)
    }

    fn with_settings_and_dir(
        initial: Option<PathBuf>,
        settings: AppSettings,
        data_dir: PathBuf,
    ) -> Self {
        // Leftover staging folders from a download interrupted by a previous
        // exit are never valid installs; remove them before any worker starts.
        fonts::cleanup_stale_optional_staging(&data_dir);
        let fonts = fonts::resolve(&settings.font, &data_dir);
        let font_label = fonts.family_label.clone();
        let epub_style = make_epub_style(&fonts, &settings.font);
        let effective_perf = effective_performance(settings.performance);
        apply_decode_profile(effective_perf);
        let (tile_limit, tile_keep) = tile_caps(effective_perf);
        let workers = worker_count(effective_perf);
        let home = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let browser_dir = initial
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .filter(|d| d.is_dir())
            .unwrap_or(home);
        let applied_style = settings.render_style();
        let mut app = Self {
            doc: None,
            page: 0,
            zoom: 1.0,
            center: egui::Vec2::ZERO,
            fit: Fit::Page,
            view_size: egui::Vec2::ZERO,
            pane_zoom: [1.0; 8],
            pane_center: [egui::Vec2::ZERO; 8],
            pane_slots: [ScaleSlot::default(); 8],
            multi_drag_pane: None,
            last_grid: None,
            pool: Pool::new(workers),
            tiles: HashMap::new(),
            epoch: 0,
            tick: 0,
            slot: ScaleSlot::default(),
            tile_limit,
            tile_keep,
            error: None,
            browser: Browser::new(browser_dir),
            show_browser: false,
            show_help: false,
            show_settings: false,
            message: String::new(),
            message_until: None,
            started: Instant::now(),
            frames: 0,
            fps: 0.0,
            view_rect: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1150.0, 820.0)),
            top_ui_bottom: 0.0,
            stable_reader_width: 0.0,
            fit_window: true,
            title_shown: "Ketab".to_string(),
            scroll: false,
            scroll_y: 0.0,
            page_tops: Vec::new(),
            pending_scroll_page: None,
            flow: false,
            flow_state: None,
            flow_wheel_accum: 0.0,
            flow_zoom_custom: false,
            top_collapsed: false,
            pan_mode: false,
            selection: None,
            selection_drag: None,
            drag_pan: false,
            pdf_words_cache: None,
            context_highlight: None,
            show_highlighter: false,
            highlighter: HighlighterUi::new(),
            show_text_settings: false,
            text_settings_ui: TextSettingsUi::new(),
            text_status: None,
            settings,
            settings_dirty: false,
            settings_changed_at: None,
            applied_theme: None,
            applied_style,
            effective_perf,
            fonts,
            font_label,
            font_status: None,
            font_downloads: FontDownloads::new(),
            pending_font_select: None,
            tracked_font_download: None,
            epub_style,
            typography_dirty_since: None,
            data_dir: data_dir.clone(),
            prefs_ui: PrefsUi::new(),
            show_search: false,
            search_query: String::new(),
            search_for: String::new(),
            search_hits: Vec::new(),
            search_index: 0,
            search_focus: false,
            annotations: AnnotationStore::load_from(&data_dir.join("annotations.json")),
            doc_key: String::new(),
            view_state: ViewState::load_in(&data_dir),
            pdf_zoom_dirty: false,
            pdf_zoom_changed_at: None,
            pdf_open_at_top: false,
            pdf_open_top_view: None,
            doc_panel: DocPanelUi::new(),
            toc: Vec::new(),
            scrubber: Scrubber::new(),
            scrubber_progress: 0.0,
            mode: AppMode::Reader,
            library: None,
            library_ui: LibraryUi::new(),
            current_book_id: None,
            progress_dirty: false,
            progress_changed_at: None,
        };

        if app.settings.library_enabled {
            app.ensure_library_loaded();
            if initial.is_none() {
                app.mode = AppMode::Library;
            }
        }
        if let Some(path) = initial {
            app.open_path(&path);
        }
        app
    }

    fn ensure_library_loaded(&mut self) {
        if self.library.is_none() {
            self.library = Some(Library::load_from(&self.data_dir));
        }
    }

    fn flush_settings(&mut self) {
        if self.settings_dirty {
            let _ = self.settings.save();
            self.settings_dirty = false;
            self.settings_changed_at = None;
        }
    }

    fn flush_progress(&mut self) {
        if self.progress_dirty {
            if let Some(lib) = &self.library {
                let _ = lib.save();
            }
            self.progress_dirty = false;
            self.progress_changed_at = None;
        }
    }

    fn flush_notes(&mut self) {
        self.doc_panel.flush(&mut self.annotations);
    }

    /// True when a PDF is displayed in the normal single-page viewer: the only
    /// context whose zoom is remembered between opens.
    fn is_single_pdf(&self) -> bool {
        self.doc
            .as_ref()
            .is_some_and(|d| d.kind == crate::book::Kind::Pdf)
            && !self.is_multi()
            && !self.is_scroll()
            && !self.is_flow()
    }

    /// Remember the effective zoom of an explicit zoom/fit action in
    /// single-page PDF viewing. The in-memory store is updated at once so
    /// switching documents restores the latest value; the disk write is
    /// debounced (`ZOOM_SAVE_DEBOUNCE`) and only armed when the stored value
    /// actually changed. Auto-fit on first layout, window resizing, scroll,
    /// multi-page and Flow never call this.
    fn remember_pdf_zoom(&mut self) {
        if self.doc_key.is_empty() || !self.is_single_pdf() {
            return;
        }
        if self.view_state.set_zoom(&self.doc_key, self.zoom) {
            self.pdf_zoom_dirty = true;
            self.pdf_zoom_changed_at = Some(Instant::now());
        }
    }

    /// Write any pending PDF zoom to `<data_dir>/view_state.json` now. Called
    /// when switching documents, leaving single-page viewing, after the
    /// debounce, on app exit/Drop, and directly by tests.
    fn flush_pdf_zoom(&mut self) {
        if self.pdf_zoom_dirty {
            match self.view_state.save() {
                Ok(()) => {
                    self.pdf_zoom_dirty = false;
                    self.pdf_zoom_changed_at = None;
                }
                Err(e) => {
                    // Keep the in-memory value and retry after the debounce;
                    // a temporary file lock or read-only moment must not lose
                    // the reader's remembered percentage.
                    self.pdf_zoom_changed_at = Some(Instant::now());
                    let message = format!("Could not save reading zoom: {e}");
                    if self.message != message {
                        self.notify(message);
                    }
                }
            }
        }
    }

    fn maybe_flush_debounced(&mut self, now: Instant) {
        if self.settings_dirty {
            // Do not write while the user is still dragging a slider.
            if self.settings_changed_at.map_or(true, |t| {
                now.duration_since(t) >= Duration::from_millis(320)
            }) {
                let _ = self.settings.save();
                self.settings_dirty = false;
                self.settings_changed_at = None;
            }
        }
        if self.progress_dirty
            && self.progress_changed_at.map_or(true, |t| {
                now.duration_since(t) >= Duration::from_millis(400)
            })
        {
            self.flush_progress();
        }
        if self.pdf_zoom_dirty
            && self
                .pdf_zoom_changed_at
                .map_or(true, |t| now.duration_since(t) >= ZOOM_SAVE_DEBOUNCE)
        {
            self.flush_pdf_zoom();
        }
    }

    fn mark_settings_changed(&mut self, now: Instant) {
        self.settings_dirty = true;
        self.settings_changed_at = Some(now);
    }

    fn notify(&mut self, text: impl Into<String>) {
        self.message = text.into();
        self.message_until = Some(Instant::now() + Duration::from_secs(MESSAGE_SECONDS));
    }

    fn active_colors(&self) -> ThemeColors {
        self.settings.colors()
    }

    fn is_multi(&self) -> bool {
        !self.flow && self.settings.pages_per_view > 1
    }

    fn is_scroll(&self) -> bool {
        !self.is_multi() && self.scroll
    }

    fn is_flow(&self) -> bool {
        self.flow
    }

    fn per_view(&self) -> usize {
        self.settings.pages_per_view.clamp(1, 8)
    }

    fn batch_size(&self) -> usize {
        if self.is_multi() {
            self.per_view()
        } else {
            1
        }
    }

    fn batch_start(&self, page: usize) -> usize {
        let n = self.batch_size();
        (page / n) * n
    }

    fn batch_len(&self, start: usize) -> usize {
        let count = self.doc.as_ref().map(|d| d.page_count()).unwrap_or(0);
        self.batch_size().min(count.saturating_sub(start))
    }

    fn active_pane(&self) -> usize {
        if self.is_multi() {
            let start = self.batch_start(self.page);
            self.page
                .saturating_sub(start)
                .min(self.per_view().saturating_sub(1))
        } else {
            0
        }
    }

    fn record_progress(&mut self) {
        let (Some(id), Some(lib), Some(doc)) = (
            self.current_book_id.clone(),
            self.library.as_mut(),
            self.doc.as_ref(),
        ) else {
            return;
        };
        if doc.page_count() == 0 {
            return;
        }
        let changed = lib.mark_opened(&id, self.page.min(doc.page_count() - 1), doc.page_count());
        if changed {
            self.progress_dirty = true;
            self.progress_changed_at = Some(Instant::now());
        }
    }

    fn sync_theme(&mut self, ctx: &egui::Context) {
        let colors = self.settings.colors();
        let mut repaint = false;
        if self.applied_theme != Some(colors) {
            apply_egui_theme(ctx, &colors);
            self.applied_theme = Some(colors);
            repaint = true;
        }
        // The raster palette can change without any theme colour changing:
        // Text contrast edits only the effective ink endpoint. Compare it
        // independently so cached tiles are regenerated for that case too.
        let style = self.settings.render_style();
        if style != self.applied_style {
            self.applied_style = style;
            // Existing tiles were rasterized with the old palette/contrast.
            self.bump_epoch();
            repaint = true;
        }
        if repaint {
            ctx.request_repaint();
        }
    }

    fn bump_epoch(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.pool.clear();
        self.tiles.clear();
        self.slot.reset();
        self.pane_slots = [ScaleSlot::default(); 8];
    }
}

impl Drop for Ketab {
    fn drop(&mut self) {
        self.flush_pdf_zoom();
        self.flush_notes();
        let _ = self.annotations.save();
        if let Some(lib) = &self.library {
            let _ = lib.save();
        }
        self.flush_settings();
    }
}

fn make_epub_style(fonts: &ResolvedFonts, font: &FontSettings) -> EpubStyle {
    EpubStyle {
        body: fonts.body.clone(),
        bold: fonts.bold.clone(),
        italic: fonts.italic.clone(),
        bold_italic: fonts.bold_italic.clone(),
        font_data: fonts.sources.clone(),
        font_size: font.size,
        line_spacing: font.line_spacing,
        letter_spacing: font.letter_spacing,
        paragraph_spacing: font.paragraph_spacing,
    }
}

fn effective_performance(mode: PerformanceMode) -> EffPerf {
    match mode {
        PerformanceMode::LowMemory => EffPerf::Low,
        PerformanceMode::Quality => EffPerf::High,
        PerformanceMode::Auto => {
            let cores = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(2);
            let low_ram = total_ram_mb().map_or(false, |mb| mb <= 4096);
            if cores <= 2 || low_ram {
                EffPerf::Low
            } else {
                EffPerf::Balanced
            }
        }
    }
}

fn worker_count(perf: EffPerf) -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    match perf {
        EffPerf::Low => 1,
        EffPerf::Balanced => cores.saturating_sub(1).clamp(1, 4),
        EffPerf::High => cores.clamp(2, 6),
    }
}

fn tile_caps(perf: EffPerf) -> (usize, usize) {
    match perf {
        // 256x256x4 bytes per tile: these caps correspond to ~25 / ~51 / ~74 MB.
        EffPerf::Low => (96, 84),
        EffPerf::Balanced => (200, 180),
        EffPerf::High => (288, 260),
    }
}

fn apply_decode_profile(perf: EffPerf) {
    // Unit tests create many app instances in parallel; the active decode
    // limits are process-global, so app tests must not race the dedicated
    // decode-limit tests that own and restore those limits.
    if cfg!(test) {
        return;
    }
    match perf {
        EffPerf::Low => crate::decode::configure_limits(
            crate::decode::LOW_MEMORY_MAX_EDGE,
            crate::decode::LOW_MEMORY_PYRAMID_LEVELS,
        ),
        _ => crate::decode::configure_limits(8192, 12),
    }
}

#[cfg(windows)]
fn total_ram_mb() -> Option<u64> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe {
        GlobalMemoryStatusEx(&mut status).ok()?;
    }
    Some(status.ullTotalPhys / (1024 * 1024))
}

#[cfg(not(windows))]
fn total_ram_mb() -> Option<u64> {
    None
}

fn contrast_color(bg: [u8; 3]) -> egui::Color32 {
    if theme::luma(bg) > 0.55 {
        egui::Color32::from_rgb(20, 22, 26)
    } else {
        egui::Color32::from_rgb(248, 248, 248)
    }
}

/// Inner size of the in-app Open browser, in logical points. It opens as a
/// small centred dialog and shrinks just enough on very narrow/short windows
/// that its title bar, close button and footer stay inside the viewport.
fn open_dialog_size(screen: egui::Rect) -> egui::Vec2 {
    const WIDTH: f32 = 528.0;
    const HEIGHT: f32 = 424.0;
    let width = WIDTH.min((screen.width() - 36.0).max(220.0));
    let height = HEIGHT.min((screen.height() - 92.0).max(180.0));
    egui::vec2(width, height)
}

fn apply_egui_theme(ctx: &egui::Context, c: &ThemeColors) {
    let mut style = (*ctx.style()).clone();
    let mut v = if c.is_dark() {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    let chrome = ThemeColors::egui_color(c.chrome);
    let card = ThemeColors::egui_color(c.card);
    let text = ThemeColors::egui_color(c.text);
    let accent = ThemeColors::egui_color(c.accent);
    let on_accent = contrast_color(c.accent);
    let border = egui::Color32::from_rgba_unmultiplied(c.muted[0], c.muted[1], c.muted[2], 70);
    v.dark_mode = c.is_dark();
    v.override_text_color = None;
    v.panel_fill = chrome;
    v.window_fill = chrome;
    v.window_stroke = egui::Stroke::new(1.0_f32, border);
    v.window_shadow = egui::Shadow {
        offset: [0, 6],
        blur: 22,
        spread: 2,
        color: egui::Color32::from_black_alpha(if c.is_dark() { 110 } else { 45 }),
    };
    v.popup_shadow = egui::Shadow {
        offset: [0, 4],
        blur: 16,
        spread: 1,
        color: egui::Color32::from_black_alpha(if c.is_dark() { 120 } else { 50 }),
    };
    v.faint_bg_color = chrome;
    v.extreme_bg_color = card;
    v.code_bg_color = card;
    v.hyperlink_color = accent;
    v.selection.bg_fill = accent;
    v.selection.stroke = egui::Stroke::new(1.0_f32, on_accent);
    v.text_cursor.stroke.color = accent;
    v.widgets.noninteractive.bg_fill = chrome;
    v.widgets.noninteractive.weak_bg_fill = chrome;
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, border);
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, text);
    // Sliders draw their rail with `inactive.bg_fill`, while buttons use
    // `weak_bg_fill`; keeping these separate makes slider tracks clearly
    // visible on card-coloured surfaces while buttons stay clean.
    v.widgets.inactive.bg_fill = ThemeColors::egui_color(mix_rgb(c.card, c.muted, 0.38));
    v.widgets.inactive.weak_bg_fill = card;
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, border);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, text);
    v.widgets.hovered.bg_fill = ThemeColors::egui_color(mix_rgb(c.card, c.accent, 0.16));
    v.widgets.hovered.weak_bg_fill = ThemeColors::egui_color(mix_rgb(c.card, c.accent, 0.16));
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, accent);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.5_f32, text);
    v.widgets.active.bg_fill = ThemeColors::egui_color(mix_rgb(c.card, c.accent, 0.30));
    v.widgets.active.weak_bg_fill = ThemeColors::egui_color(mix_rgb(c.card, c.accent, 0.30));
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, accent);
    v.widgets.active.fg_stroke = egui::Stroke::new(1.5_f32, text);
    v.widgets.open.bg_fill = ThemeColors::egui_color(mix_rgb(c.card, c.accent, 0.20));
    v.widgets.open.weak_bg_fill = ThemeColors::egui_color(mix_rgb(c.card, c.accent, 0.20));
    v.widgets.open.bg_stroke = egui::Stroke::new(1.0_f32, accent);
    v.widgets.open.fg_stroke = egui::Stroke::new(1.0_f32, text);
    v.slider_trailing_fill = true;
    v.error_fg_color = egui::Color32::from_rgb(228, 111, 111);
    v.warn_fg_color = egui::Color32::from_rgb(225, 172, 74);
    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(9.0, 4.0);
    style.spacing.interact_size = egui::vec2(36.0, 24.0);
    style.text_styles = [
        (egui::TextStyle::Body, egui::FontId::proportional(14.0)),
        (egui::TextStyle::Button, egui::FontId::proportional(14.0)),
        (egui::TextStyle::Small, egui::FontId::proportional(12.0)),
        (egui::TextStyle::Heading, egui::FontId::proportional(18.0)),
        (egui::TextStyle::Monospace, egui::FontId::monospace(12.5)),
    ]
    .into();
    ctx.set_style(style);
}

// ---------------------------------------------------------------------------
// Opening documents, typography reflow, performance profile and library actions
// ---------------------------------------------------------------------------

impl Ketab {
    fn load_document(&self, path: &Path) -> Result<Document, String> {
        Document::open_with_style(path, Some(&self.epub_style))
    }

    fn open_path(&mut self, path: &Path) {
        if let Err(e) = self.open_path_inner(path) {
            if self.doc.is_none() {
                self.error = Some(e.clone());
            }
            if self.mode == AppMode::Library {
                self.library_ui.set_error(e);
            } else {
                self.notify(format!(
                    "Could not open {}: {e}",
                    crate::util::file_name(path)
                ));
            }
        }
    }

    fn open_path_inner(&mut self, path: &Path) -> Result<(), String> {
        let doc = Arc::new(self.load_document(path)?);
        if self.settings.library_enabled {
            self.ensure_library_loaded();
        }
        // Commit any annotation draft for the document we are leaving.
        self.flush_notes();
        let _ = self.annotations.save();
        self.clear_selection();
        self.selection_drag = None;
        self.drag_pan = false;
        self.pdf_words_cache = None;
        // Persist any pending zoom for the document we are leaving before
        // `doc_key`, zoom and fit are reset for the new one.
        self.flush_pdf_zoom();
        let next_key = annotations_key(path);
        let saved_pdf_zoom = if doc.kind == crate::book::Kind::Pdf {
            self.view_state.zoom(&next_key)
        } else {
            None
        };

        let count = doc.page_count();
        let can_flow = doc.supports_flow();
        if self.flow && !can_flow {
            self.flow = false;
            self.scroll = false;
            self.settings.pages_per_view = 1;
        }
        if let Some(old_doc) = self.doc.as_ref() {
            old_doc.set_flow_layout(None);
        }
        self.flow_state = None;
        let old_multi = self.is_multi();
        let prev_scroll = self.scroll;
        self.epoch = self.epoch.wrapping_add(1);
        self.pool.clear();
        self.tiles.clear();
        self.slot.reset();
        self.page_tops.clear();
        self.scroll_y = 0.0;
        let flow_kept = self.flow && can_flow;
        // Only a PDF that lands in the normal single-page viewer gets zoom
        // memory: opening into continuous scroll or the multi-page grid keeps
        // its existing fit behaviour and never reads or writes `view_state`.
        let single_pdf =
            doc.kind == crate::book::Kind::Pdf && !flow_kept && !old_multi && !prev_scroll;
        if flow_kept {
            let cols = flow_effective_columns(self.settings.flow_columns, self.settings.flow_width);
            self.zoom = self.flow_fit_zoom_for(self.view_rect, cols);
            self.flow_zoom_custom = false;
        } else if single_pdf {
            // A PDF opened in single-page viewing starts at actual 100%, or at
            // the fixed percentage remembered from an earlier visit. It is
            // deliberately not auto-fitted to the window.
            self.zoom = saved_pdf_zoom.unwrap_or(1.0);
        } else {
            self.zoom = 1.0;
        }
        self.center = egui::Vec2::ZERO;
        self.view_size = egui::Vec2::ZERO;
        self.fit = if flow_kept {
            Fit::Free
        } else if !old_multi && prev_scroll {
            Fit::Width
        } else if single_pdf {
            Fit::Free
        } else {
            Fit::Page
        };
        self.search_hits.clear();
        self.search_for.clear();
        self.search_index = 0;
        self.show_search = false;
        self.doc_key = next_key;
        self.doc_panel.reset_for_document();
        self.doc_panel.open = false;
        self.toc = doc.toc();
        self.doc = Some(doc.clone());
        self.rebuild_layout();

        // Resume where the reader stopped if this document is in the library.
        let saved_page = self
            .library
            .as_ref()
            .and_then(|l| l.find_by_path(path))
            .filter(|b| !b.deleted)
            .map(|b| b.progress_page)
            .unwrap_or(0);
        let page = saved_page.min(count.saturating_sub(1));
        self.current_book_id = self
            .library
            .as_ref()
            .and_then(|l| l.find_by_path(path))
            .map(|b| b.id.clone());
        self.page = if old_multi { page } else { page };
        if old_multi {
            self.reset_panes_for_current_batch();
        }
        self.pending_scroll_page = if self.is_scroll() { Some(page) } else { None };
        if self.is_scroll() {
            // page_tops/zoom are laid out properly on the first viewer frame.
            self.page = page;
        }
        if single_pdf {
            // The remembered zoom is a fixed percentage with the page centred
            // in the viewer, independent of the window size.
            let (pw, ph) = self.page_size_of(self.page);
            self.center = egui::vec2(pw * 0.5, ph * 0.5);
        }
        self.pdf_open_at_top = single_pdf;
        self.pdf_open_top_view = None;

        self.error = None;
        self.message.clear();
        self.mode = AppMode::Reader;
        self.show_browser = false;
        if let Some(parent) = path.parent() {
            if parent.is_dir() {
                self.browser.dir = parent.to_path_buf();
                self.browser.path_text = parent.display().to_string();
                self.browser.needs_refresh = true;
            }
        }
        self.record_progress();
        Ok(())
    }

    /// Re-open the current document after the performance profile changed so
    /// new decode limits apply to it as well. Keeps the current page.
    fn reopen_for_profile_change(&mut self) {
        let Some(path) = self.doc.as_ref().map(|d| d.path.clone()) else {
            return;
        };
        let keep_page = self.page;
        let old_multi = self.is_multi();
        let prev_scroll = self.is_scroll();
        let doc = match self.load_document(&path) {
            Ok(d) => Arc::new(d),
            Err(e) => {
                self.notify(format!("Could not reload document: {e}"));
                return;
            }
        };
        self.flush_notes();
        if let Some(old_doc) = self.doc.as_ref() {
            old_doc.set_flow_layout(None);
        }
        let flow_kept = self.flow && doc.supports_flow();
        self.flow_state = None;
        if self.flow && !flow_kept {
            self.flow = false;
            self.scroll = false;
            self.settings.pages_per_view = 1;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.pool.clear();
        self.tiles.clear();
        self.slot.reset();
        let count = doc.page_count();
        self.toc = doc.toc();
        self.doc = Some(doc);
        self.rebuild_layout();
        self.page = keep_page.min(count.saturating_sub(1));
        self.search_hits.clear();
        self.search_for.clear();
        self.search_index = 0;
        self.doc_panel.reset_for_document();
        if flow_kept {
            let cols = flow_effective_columns(self.settings.flow_columns, self.settings.flow_width);
            self.zoom = self.flow_fit_zoom_for(self.view_rect, cols);
            self.flow_zoom_custom = false;
            self.fit = Fit::Free;
            self.view_size = egui::Vec2::ZERO;
            self.slot.reset();
        } else if old_multi {
            self.reset_panes_for_current_batch();
        } else if prev_scroll {
            self.pending_scroll_page = Some(self.page);
            self.view_size = egui::Vec2::ZERO;
        } else {
            self.center = {
                let (pw, ph) = self.page_size_of(self.page);
                egui::vec2(pw * 0.5, ph * 0.5)
            };
            if self.is_single_pdf() {
                // Reloading a PDF in single-page viewing (performance profile
                // change) keeps the remembered fixed zoom instead of refitting.
                // The reload itself never writes or overwrites the stored zoom.
                self.zoom = self.view_state.zoom(&self.doc_key).unwrap_or(1.0);
                self.fit = Fit::Free;
                self.pdf_open_at_top = true;
                self.pdf_open_top_view = None;
            } else {
                self.fit = Fit::Page;
                self.pdf_open_at_top = false;
                self.pdf_open_top_view = None;
            }
            self.view_size = egui::Vec2::ZERO;
        }
    }

    fn reset_panes_for_current_batch(&mut self) {
        self.pane_zoom = [1.0; 8];
        self.pane_slots = [ScaleSlot::default(); 8];
        self.multi_drag_pane = None;
        for i in 0..8 {
            self.pane_center[i] = egui::Vec2::ZERO;
        }
        let Some(doc) = self.doc.as_ref() else { return };
        let start = self.batch_start(self.page);
        let len = self.batch_len(start);
        for i in 0..8 {
            if i < len {
                let (pw, ph) = doc.page_size(start + i);
                self.pane_center[i] = egui::vec2(pw * 0.5, ph * 0.5);
            }
        }
    }

    /// Capture a canonical, typography-independent token for the passage at
    /// the current reading focus: viewport centre in Single/Scroll, or the
    /// Flow focus line. Returns None for non-EPUB documents.
    fn current_epub_anchor(&self) -> Option<String> {
        let doc = self.doc.as_ref()?;
        if !doc.supports_flow() || doc.page_count() == 0 {
            return None;
        }
        if self.is_flow() {
            if let Some(st) = self.flow_state.as_ref() {
                // With a camera that can position the reading focus line
                // (single-column at any zoom, or magnified parallel columns),
                // read the passage actually under that focus line. The stored
                // cursor may predate a pointer-focal zoom, which by design
                // does not replace the logical cursor; anchoring a font
                // change to that stale cursor would jump away from what the
                // reader is looking at. A fitted parallel spread shows the
                // whole row at once, so it keeps its turn/jump cursor token.
                let fitted_spread = st.layout.columns > 1 && self.zoom <= st.fit_zoom + 1e-4;
                if !fitted_spread {
                    if let Some(live) = self.flow_cursor_from_view(st, self.view_rect) {
                        return Some(live.token);
                    }
                }
                if let Some(cursor) = st.cursor.as_ref() {
                    return Some(cursor.token.clone());
                }
            }
            // Before the first Flow layout exists the fixed layout can still
            // provide the token for the current page.
        }
        let count = doc.page_count();
        if self.is_scroll() {
            let view = self.view_rect;
            let (page, fy) = self.scroll_anchor(view.center(), view)?;
            let (pw, ph) = doc.page_size(page);
            doc.anchor_token_at_page_point(page, pw * 0.5, fy * ph)
        } else if self.is_multi() && !self.is_flow() {
            let page = self.page.min(count - 1);
            let (pw, ph) = doc.page_size(page);
            doc.anchor_token_at_page_point(page, pw * 0.5, ph * 0.5)
        } else {
            let view = self.view_rect;
            let page = self.page.min(count - 1);
            let (pw, ph) = doc.page_size(page);
            let pt = if self.is_flow() {
                egui::vec2(pw * 0.5, ph * 0.5)
            } else {
                self.page_point(view.center(), view)
            };
            doc.anchor_token_at_page_point(page, pt.x.clamp(0.0, pw), pt.y.clamp(0.0, ph))
        }
    }

    /// Context saved alongside a new/edited note or bookmark: the current
    /// typography snapshot plus a semantic anchor token (EPUB only).
    fn current_mark_context(&self) -> MarkContext {
        if !self.doc.as_ref().is_some_and(|d| d.supports_flow()) {
            return MarkContext::default();
        }
        MarkContext::new(
            Some(SavedTypography::from_font_settings(&self.settings.font)),
            self.current_epub_anchor(),
        )
    }

    fn apply_typography(&mut self, ctx: &egui::Context) {
        let anchor = self.current_epub_anchor();
        self.apply_typography_at(anchor, None, ctx);
    }

    /// Re-resolve fonts, reload the EPUB with the current `settings.font`, and
    /// restore `anchor` in the freshly laid-out book. `fallback_page` is used
    /// when no anchor is supplied or the anchor cannot be resolved (legacy
    /// marks, images-only books, etc.).
    fn apply_typography_at(
        &mut self,
        anchor: Option<String>,
        fallback_page: Option<usize>,
        ctx: &egui::Context,
    ) {
        self.typography_dirty_since = None;
        self.clear_selection();
        self.selection_drag = None;
        self.drag_pan = false;
        self.settings.font.clamp();
        self.fonts = fonts::resolve(&self.settings.font, &self.data_dir);
        self.font_label = self.fonts.family_label.clone();
        self.epub_style = make_epub_style(&self.fonts, &self.settings.font);
        let Some(doc) = self.doc.as_ref() else { return };
        if doc.kind != crate::book::Kind::Epub {
            self.text_status = Some("PDFs and comics keep their original layout.".into());
            return;
        }
        let path = doc.path.clone();
        let old_count = doc.page_count();
        let old_page = self.page;
        let new_doc = match self.load_document(&path) {
            Ok(d) => Arc::new(d),
            Err(e) => {
                self.notify(format!("Could not reflow this book: {e}"));
                return;
            }
        };
        self.flush_notes();
        if let Some(old_doc) = self.doc.as_ref() {
            old_doc.set_flow_layout(None);
        }
        let flow_kept = self.flow;
        self.flow_state = None;
        self.flow_wheel_accum = 0.0;
        self.pending_scroll_page = None;
        let new_count = new_doc.page_count();
        self.epoch = self.epoch.wrapping_add(1);
        self.pool.clear();
        self.tiles.clear();
        self.slot.reset();
        self.toc = new_doc.toc();
        self.doc = Some(new_doc.clone());
        self.rebuild_layout();
        let ratio = if old_count > 1 {
            old_page as f32 / (old_count - 1) as f32
        } else {
            0.0
        };
        let ratio_page = ((new_count.saturating_sub(1) as f32) * ratio).round() as usize;
        let mut target_page = fallback_page
            .unwrap_or(ratio_page)
            .min(new_count.saturating_sub(1));
        self.page = target_page;
        self.doc_panel.reset_for_document();

        if flow_kept {
            self.fit = Fit::Free;
            self.view_size = egui::Vec2::ZERO;
            self.slot.reset();
            let view = self.view_rect;
            if self.flow_reflow(view, anchor.clone(), Some(target_page)) {
                if let Some(cursor) = self.flow_state.as_ref().and_then(|st| st.cursor.as_ref()) {
                    target_page = cursor.pos.source_page.min(new_count.saturating_sub(1));
                }
            }
        } else if self.is_multi() {
            if let Some(tok) = anchor.as_deref() {
                if let Some(loc) = new_doc.locate_anchor_fixed(tok) {
                    target_page = loc.page.min(new_count.saturating_sub(1));
                    self.page = target_page;
                }
            }
            self.reset_panes_for_current_batch();
        } else if self.is_scroll() {
            let mut anchored = false;
            if let Some(tok) = anchor.as_deref() {
                if let Some(loc) = new_doc.locate_anchor_fixed(tok) {
                    let page = loc.page.min(new_count.saturating_sub(1));
                    let view = self.view_rect;
                    if view.width() > 0.0 && view.height() > 0.0 {
                        let top = self.page_tops.get(page).copied().unwrap_or(0.0) * self.zoom
                            + page as f32 * SCROLL_GAP;
                        // Keep the same passage under the viewport centre,
                        // exactly where the reader was looking while editing.
                        self.scroll_y = view.min.y + top + loc.y * self.zoom - view.center().y;
                        self.clamp_scroll(view);
                    }
                    self.page = page;
                    target_page = page;
                    anchored = true;
                }
            }
            if !anchored {
                self.pending_scroll_page = Some(target_page);
            }
        } else {
            if let Some(tok) = anchor.as_deref() {
                if let Some(loc) = new_doc.locate_anchor_fixed(tok) {
                    target_page = loc.page.min(new_count.saturating_sub(1));
                    self.page = target_page;
                }
            }
            let (pw, ph) = self.page_size_of(self.page);
            self.center = egui::vec2(pw * 0.5, ph * 0.5);
            if self.fit == Fit::Free {
                self.fit = Fit::Page;
            }
            self.view_size = egui::Vec2::ZERO;
        }
        self.refresh_search_after_reflow(target_page, ctx);
        self.record_progress();
        self.text_status = Some(format!("Applied · {new_count} pages"));
        self.notify(format!("Text layout updated - {new_count} pages"));
    }

    fn apply_performance_profile(&mut self) {
        let new_eff = effective_performance(self.settings.performance);
        if new_eff == self.effective_perf {
            return;
        }
        self.effective_perf = new_eff;
        apply_decode_profile(new_eff);
        let (limit, keep) = tile_caps(new_eff);
        self.tile_limit = limit;
        self.tile_keep = keep;
        self.pool = Pool::new(worker_count(new_eff));
        self.reopen_for_profile_change();
    }

    fn enable_library(&mut self) {
        self.settings.library_enabled = true;
        self.mark_settings_changed(Instant::now());
        self.ensure_library_loaded();
        self.mode = AppMode::Library;
        self.flush_settings();
        if self.library.is_none() {
            self.library_ui
                .set_error("Could not create library storage.");
        }
    }

    fn disable_library(&mut self) {
        self.flush_progress();
        if let Some(lib) = &self.library {
            let _ = lib.save();
        }
        self.settings.library_enabled = false;
        self.mark_settings_changed(Instant::now());
        self.flush_settings();
        self.library = None;
        self.current_book_id = None;
        self.progress_dirty = false;
        if self.mode == AppMode::Library {
            self.mode = AppMode::Reader;
        }
        self.notify("Library turned off. Your saved library is kept on this computer.");
    }

    fn add_library_books(&mut self) {
        if self.library.is_none() {
            return;
        }
        let path = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mut dir = self
            .doc
            .as_ref()
            .and_then(|d| d.path.parent().map(|p| p.to_path_buf()))
            .unwrap_or(path);
        if dir.is_file() {
            dir = dir.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        }
        let _ = dir;
        let picked = crate::dialogs::open_files(
            "Add books to library",
            &[
                ("Books and documents", "*.epub;*.pdf;*.cbz;*.zip;*.jpg;*.jpeg;*.png;*.webp;*.gif;*.bmp;*.tif;*.tiff;*.tga;*.dds;*.hdr;*.ico;*.pnm;*.avif;*.heic"),
                ("All files", "*.*"),
            ],
            true,
        );
        match picked {
            Ok(paths) if paths.is_empty() => {}
            Ok(paths) => self.add_library_paths(&paths),
            Err(e) => self.library_ui.set_error(e),
        }
    }

    /// Add files chosen in the native picker (or supplied by tests) and save.
    /// While a custom category is open, every selected book is also filed
    /// there, so it stays visible where the user added it as well as in All.
    /// Built-in views (All, Recently Read, Favorites, Read, Deleted) keep the
    /// plain library-only behaviour.
    fn add_library_paths(&mut self, paths: &[PathBuf]) {
        let Some(lib) = self.library.as_mut() else {
            return;
        };
        let target = self.library_ui.active_category().map(str::to_owned);
        let (added, errors) = match target.as_deref() {
            Some(category) => lib.add_books_to_category(paths, category),
            None => lib.add_books(paths),
        };
        if let Some(lib) = &self.library {
            let _ = lib.save();
        }
        if errors.is_empty() {
            self.library_ui.set_status(format!(
                "Added {added} book{}.",
                if added == 1 { "" } else { "s" }
            ));
        } else {
            self.library_ui.set_error(format!(
                "Added {added}; skipped {}: {}",
                errors.len(),
                errors.join("; ")
            ));
        }
    }

    fn import_library_dialog(&mut self) {
        if self.library.is_none() {
            return;
        }
        let picked = crate::dialogs::open_files(
            "Import Ketab library",
            &[
                ("Ketab library export", "*.ketablib.json;*.ketablib;*.json"),
                ("All files", "*.*"),
            ],
            false,
        );
        match picked {
            Ok(paths) if !paths.is_empty() => {
                let path = &paths[0];
                let result = self.library.as_mut().unwrap().import_from(path);
                match result {
                    Ok(report) => {
                        if let Some(lib) = &self.library {
                            let _ = lib.save();
                        }
                        self.library_ui.set_status(format!(
                            "Library imported: {} new, {} merged, {} categories added, {} covers restored.",
                            report.added, report.merged, report.categories_added, report.covers_written
                        ));
                    }
                    Err(e) => self.library_ui.set_error(format!("Import failed: {e}")),
                }
            }
            Ok(_) => {}
            Err(e) => self.library_ui.set_error(e),
        }
    }

    fn export_library_dialog(&mut self) {
        let Some(lib) = &self.library else { return };
        let picked = crate::dialogs::save_file(
            "Export Ketab library",
            "ketab-library.ketablib.json",
            &[
                ("Ketab library export", "*.ketablib.json;*.json"),
                ("All files", "*.*"),
            ],
            "json",
        );
        match picked {
            Ok(Some(path)) => match lib.export_to(&path) {
                Ok(report) => self.library_ui.set_status(format!(
                    "Library exported: {} books, {} covers, {} KB.",
                    report.books,
                    report.covers,
                    (report.bytes + 1023) / 1024
                )),
                Err(e) => self.library_ui.set_error(format!("Export failed: {e}")),
            },
            Ok(None) => {}
            Err(e) => self.library_ui.set_error(e),
        }
    }

    fn handle_library_action(&mut self, action: LibraryAction) {
        match action {
            LibraryAction::Open(path) => {
                let id = self
                    .library
                    .as_ref()
                    .and_then(|l| l.find_by_path(&path))
                    .map(|b| b.id.clone());
                if let Err(e) = self.open_path_inner(&path) {
                    self.library_ui.set_error(format!(
                        "Could not open {}: {e}",
                        crate::util::file_name(&path)
                    ));
                } else if let Some(id) = id {
                    self.current_book_id = Some(id);
                }
            }
            LibraryAction::BackToReader => {
                if self.doc.is_some() {
                    self.mode = AppMode::Reader;
                }
            }
            LibraryAction::AddBooks => self.add_library_books(),
            LibraryAction::ImportLibrary => self.import_library_dialog(),
            LibraryAction::ExportLibrary => self.export_library_dialog(),
            LibraryAction::DisableLibrary => self.disable_library(),
        }
    }

    fn handle_prefs_actions(
        &mut self,
        outcome: &crate::prefs_ui::PrefsOutcome,
        ctx: &egui::Context,
    ) {
        let now = Instant::now();
        if outcome.changed {
            self.settings.sanitize();
            self.mark_settings_changed(now);
            if outcome.typography_changed {
                self.typography_dirty_since = Some(now);
            }
            if let Some(enabled) = outcome.library_toggled {
                if enabled {
                    self.enable_library();
                } else {
                    self.disable_library();
                }
            }
            // Changing the performance mode creates a new pool and reloads the
            // current document so decode limits take effect immediately.
            let new_eff = effective_performance(self.settings.performance);
            if new_eff != self.effective_perf {
                self.apply_performance_profile();
            }
        }
        if let Some(action) = &outcome.action {
            match action {
                PrefsAction::ImportFont => {
                    match crate::dialogs::open_files(
                        "Add a font",
                        &[
                            ("TrueType / OpenType font", "*.ttf;*.otf"),
                            ("All files", "*.*"),
                        ],
                        false,
                    ) {
                        Ok(paths) if !paths.is_empty() => {
                            match fonts::import_font(
                                &paths[0],
                                &mut self.settings.font,
                                &self.data_dir,
                            ) {
                                Ok(font) => {
                                    self.font_status = Some(format!("Added font: {}", font.name));
                                    self.settings_dirty = true;
                                    self.settings_changed_at = Some(now);
                                    self.apply_typography(ctx);
                                }
                                Err(e) => {
                                    self.font_status = Some(format!("Could not add font: {e}"))
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(e) => self.font_status = Some(e),
                    }
                }
                PrefsAction::RemoveFont(id) => {
                    match fonts::remove_font(id, &mut self.settings.font, &self.data_dir) {
                        Ok(()) => {
                            self.font_status = Some("Custom font removed.".into());
                            self.settings_dirty = true;
                            self.settings_changed_at = Some(now);
                            self.apply_typography(ctx);
                        }
                        Err(e) => self.font_status = Some(format!("Could not remove font: {e}")),
                    }
                }
                PrefsAction::DownloadOptionalFont(key) => {
                    self.request_optional_font_download(key, false, ctx)
                }
                PrefsAction::SelectOptionalFont(key) => {
                    self.request_optional_font_download(key, true, ctx)
                }
                PrefsAction::RemoveOptionalFont(key) => {
                    self.remove_downloaded_optional_font(key, ctx)
                }
                PrefsAction::ImportLibrary => self.import_library_dialog(),
                PrefsAction::ExportLibrary => self.export_library_dialog(),
                PrefsAction::ResetDefaults => {
                    let customs = self.settings.font.custom.clone();
                    let was_library = self.settings.library_enabled;
                    let mut restored = AppSettings::default();
                    restored.font.custom = customs;
                    self.settings = restored;
                    self.settings_dirty = true;
                    self.settings_changed_at = Some(now);
                    self.font_status = Some("Settings reset to defaults.".into());
                    if was_library {
                        self.disable_library();
                    }
                    self.apply_performance_profile();
                    self.apply_typography(ctx);
                    self.sync_theme(ctx);
                    self.notify("Settings reset to defaults.");
                }
                PrefsAction::OpenDataFolder => {
                    let dir = self.data_dir.clone();
                    let _ = std::fs::create_dir_all(&dir);
                    #[cfg(windows)]
                    {
                        let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = &dir;
                    }
                }
            }
        }
        // Apply the new palette immediately so the settings window itself
        // reflects colour changes without waiting for another frame.
        self.sync_theme(ctx);
    }

    /// Ask the download manager to fetch an optional family. `select_after`
    /// remembers the family as the pending selection so that a successful
    /// install immediately becomes the active typography and reflows the EPUB.
    /// Failure never changes the current font or settings.
    fn request_optional_font_download(
        &mut self,
        key: &str,
        select_after: bool,
        ctx: &egui::Context,
    ) {
        let outcome = self.font_downloads.start(key, &self.data_dir);
        self.handle_optional_download_start(key, select_after, outcome, ctx);
    }

    fn handle_optional_download_start(
        &mut self,
        key: &str,
        select_after: bool,
        outcome: StartOutcome,
        ctx: &egui::Context,
    ) {
        let Some(entry) = fonts::optional(key) else {
            self.font_status =
                Some("Could not download the requested font: unknown font.".to_string());
            return;
        };
        let label = entry.label;
        if select_after {
            self.pending_font_select = Some(entry.key.to_string());
        }
        match outcome {
            StartOutcome::Started => {
                self.tracked_font_download = Some(entry.key.to_string());
                let message = format!("Downloading {label}…");
                self.font_status = Some(message.clone());
                if self.show_text_settings {
                    self.text_status = Some(message);
                }
            }
            StartOutcome::AlreadyDownloading => {
                if select_after {
                    self.tracked_font_download = Some(entry.key.to_string());
                    self.font_status = Some(format!(
                        "Still downloading {label}… it will be applied when ready."
                    ));
                } else {
                    self.font_status = Some(format!("{label} is already downloading."));
                }
            }
            StartOutcome::AlreadyInstalled => {
                if select_after {
                    self.pending_font_select = None;
                    self.apply_downloaded_optional_font(entry.key, ctx);
                    self.font_status = Some(format!(
                        "{label} is already installed and has been applied."
                    ));
                } else {
                    self.font_status = Some(format!("{label} is already installed."));
                }
            }
            StartOutcome::UnknownFont => {
                if self.pending_font_select.as_deref() == Some(entry.key) {
                    self.pending_font_select = None;
                }
                self.font_status =
                    Some("Could not download the requested font: unknown font.".to_string());
            }
            StartOutcome::Failed(error) => {
                if self.pending_font_select.as_deref() == Some(entry.key) {
                    self.pending_font_select = None;
                }
                let message = format!("Could not download {label}: {error}");
                self.font_status = Some(message.clone());
                self.text_status = Some(message);
            }
        }
    }

    /// Test-only entry point that drives the real background-worker path with a
    /// local fixture transport instead of WinHTTP.
    #[cfg(test)]
    fn start_optional_font_download_with<
        T: crate::font_download::FontTransport + Send + 'static,
    >(
        &mut self,
        key: &str,
        select_after: bool,
        transport: T,
        ctx: &egui::Context,
    ) {
        let outcome = self
            .font_downloads
            .start_with(key, &self.data_dir, transport);
        self.handle_optional_download_start(key, select_after, outcome, ctx);
    }

    /// Install a downloaded optional family as the active EPUB typography and
    /// reflow through the normal typography path.
    fn apply_downloaded_optional_font(&mut self, key: &str, ctx: &egui::Context) {
        let Some(entry) = fonts::optional(key) else {
            return;
        };
        let now = Instant::now();
        self.settings.font.family = entry.key.to_string();
        self.settings_dirty = true;
        self.settings_changed_at = Some(now);
        self.apply_typography(ctx);
        let pages = self.doc.as_ref().map(|doc| doc.page_count()).unwrap_or(0);
        if self.show_text_settings {
            self.text_status = Some(format!(
                "Downloaded {} · Applied · {pages} pages",
                entry.label
            ));
        }
    }

    /// Remove a downloaded optional family. If it is currently selected, switch
    /// back to generic serif and reflow; otherwise the current book is untouched.
    fn remove_downloaded_optional_font(&mut self, key: &str, ctx: &egui::Context) {
        let Some(entry) = fonts::optional(key) else {
            self.font_status = Some("Could not remove the font: unknown font.".to_string());
            return;
        };
        let label = entry.label;
        match fonts::remove_optional_font(&self.data_dir, entry.key) {
            Ok(removed) => {
                if self.pending_font_select.as_deref() == Some(entry.key) {
                    self.pending_font_select = None;
                }
                let was_selected = self.settings.font.family == entry.key;
                if was_selected {
                    let now = Instant::now();
                    self.settings.font.family = "serif".to_string();
                    self.settings_dirty = true;
                    self.settings_changed_at = Some(now);
                    self.apply_typography(ctx);
                    let message = format!("Removed downloaded {label}. Switched back to Serif.");
                    self.font_status = Some(message.clone());
                    if self.show_text_settings {
                        self.text_status = Some(format!("Removed {label} · Switched to Serif"));
                    }
                } else {
                    let message = if removed {
                        format!("Removed downloaded font: {label}.")
                    } else {
                        format!("{label} is not downloaded.")
                    };
                    self.font_status = Some(message.clone());
                    if self.show_text_settings {
                        self.text_status = Some(message);
                    }
                }
            }
            Err(error) => {
                let message = format!("Could not remove {label}: {error}");
                self.font_status = Some(message.clone());
                self.text_status = Some(message);
            }
        }
    }

    /// Drain download worker events and apply their UI/typography effects. Called
    /// once at the start of every frame; never blocks on workers.
    fn poll_font_downloads(&mut self, ctx: &egui::Context) {
        let events = self.font_downloads.poll();
        for event in events {
            match event {
                DownloadEvent::Progress {
                    key,
                    received,
                    total,
                } => {
                    if self.tracked_font_download.as_deref() != Some(key.as_str()) {
                        continue;
                    }
                    let Some(entry) = fonts::optional(&key) else {
                        continue;
                    };
                    let percent = if total == 0 {
                        0
                    } else {
                        (received.min(total) as f64 * 100.0 / total as f64).round() as u8
                    };
                    let message = format!("Downloading {}… {percent}%", entry.label);
                    if self.font_status.as_deref() != Some(message.as_str()) {
                        self.font_status = Some(message.clone());
                        if self.show_text_settings {
                            self.text_status = Some(message);
                        }
                    }
                }
                DownloadEvent::Finished { key, result } => {
                    let Some(entry) = fonts::optional(&key) else {
                        continue;
                    };
                    let label = entry.label;
                    if self.tracked_font_download.as_deref() == Some(key.as_str()) {
                        self.tracked_font_download = None;
                    }
                    match result {
                        Ok(()) => {
                            if self.pending_font_select.as_deref() == Some(key.as_str()) {
                                self.pending_font_select = None;
                                self.apply_downloaded_optional_font(&key, ctx);
                                self.font_status = Some(format!("{label} downloaded and applied."));
                            } else {
                                let message = format!(
                                    "{label} downloaded. Choose it from the font list to use it."
                                );
                                self.font_status = Some(message.clone());
                                if self.show_text_settings {
                                    self.text_status = Some(format!("{label} downloaded"));
                                }
                            }
                        }
                        Err(error) => {
                            if self.pending_font_select.as_deref() == Some(key.as_str()) {
                                self.pending_font_select = None;
                            }
                            let message = if error.starts_with("Could not download") {
                                error
                            } else {
                                format!("Could not download {label}: {error}")
                            };
                            self.font_status = Some(message.clone());
                            self.text_status = Some(message);
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// View geometry, zoom, fit and input
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OverlayHit {
    None,
    Prev,
    Next,
    Scrubber,
}

impl Ketab {
    fn page_size_of(&self, page: usize) -> (f32, f32) {
        match &self.doc {
            Some(d) => d.page_size(page),
            None => (1000.0, 1400.0),
        }
    }

    fn page_size(&self) -> (f32, f32) {
        self.page_size_of(self.page)
    }

    fn rebuild_layout(&mut self) {
        let n = self.doc.as_ref().map(|d| d.page_count()).unwrap_or(0);
        let mut tops = Vec::with_capacity(n);
        let mut acc = 0.0f32;
        for i in 0..n {
            tops.push(acc);
            acc += self.page_size_of(i).1;
        }
        self.page_tops = tops;
    }

    fn snap(&self, p: egui::Pos2, ppp: f32) -> egui::Pos2 {
        egui::pos2((p.x * ppp).round() / ppp, (p.y * ppp).round() / ppp)
    }

    fn page_point(&self, screen: egui::Pos2, view: egui::Rect) -> egui::Vec2 {
        let c = view.center();
        self.center + egui::vec2(screen.x - c.x, screen.y - c.y) / self.zoom.max(1e-5)
    }

    fn page_screen_rect(&self, view: egui::Rect, ppp: f32) -> egui::Rect {
        let (pw, ph) = self.page_size();
        let c = view.center();
        let min = egui::pos2(
            c.x - self.center.x * self.zoom,
            c.y - self.center.y * self.zoom,
        );
        let min = self.snap(min, ppp);
        egui::Rect::from_min_size(min, egui::vec2(pw * self.zoom, ph * self.zoom))
    }

    /// Top-left home position for a fixed-zoom PDF page: a page that fits the
    /// viewer stays centred; a larger page starts with a small, zoom-compensated
    /// margin so its title and opening lines are visible.
    fn pdf_home_center(view: egui::Rect, pw: f32, ph: f32, zoom: f32) -> egui::Vec2 {
        let z = zoom.max(1e-5);
        let vis_w = view.width() / z;
        let vis_h = view.height() / z;
        let margin = 10.0 / z;
        let x = if pw <= vis_w {
            pw * 0.5
        } else {
            (vis_w * 0.5 - margin).max(0.0)
        };
        let y = if ph <= vis_h {
            ph * 0.5
        } else {
            (vis_h * 0.5 - margin).max(0.0)
        };
        egui::vec2(x, y)
    }

    fn apply_fit(&mut self, view: egui::Rect) {
        let (pw, ph) = self.page_size();
        if pw <= 0.0 || ph <= 0.0 || view.width() <= 0.0 || view.height() <= 0.0 {
            return;
        }
        self.center = egui::vec2(pw * 0.5, ph * 0.5);
        match self.fit {
            Fit::Page => {
                let z = if self.scroll {
                    (view.height() - 12.0) / ph
                } else {
                    ((view.width() - 12.0) / pw).min((view.height() - 12.0) / ph)
                };
                self.zoom = z.clamp(MIN_ZOOM, MAX_ZOOM);
            }
            Fit::Width => {
                // In continuous scroll the width fit is tied to the reader
                // window, not to the temporarily narrower central panel. That
                // keeps Reset at the same percentage with Contents/Notes open
                // or closed; the passage stays anchored across actual window
                // resizes by scroll_refit_for_view_change below.
                let width = if self.is_scroll() && self.stable_reader_width > 0.0 {
                    self.stable_reader_width.max(view.width())
                } else {
                    view.width()
                };
                let z = (width - 8.0) / pw;
                self.zoom = z.clamp(MIN_ZOOM, MAX_ZOOM);
            }
            Fit::Free => {}
        }
        if self.scroll {
            self.center.x = 0.0;
        }
    }

    fn clamp_pan(&mut self, view: egui::Rect) {
        let (pw, ph) = self.page_size();
        if !self.zoom.is_finite() || self.zoom <= 0.0 || view.width() <= 0.0 || view.height() <= 0.0
        {
            return;
        }
        let keep = 40.0f32.min(view.width() * 0.5).min(view.height() * 0.5);
        let free_x = (view.width() * 0.5 - keep) / self.zoom;
        let free_y = (view.height() * 0.5 - keep) / self.zoom;
        self.center.x = self.center.x.clamp(-free_x, pw + free_x);
        self.center.y = self.center.y.clamp(-free_y, ph + free_y);
    }

    fn set_zoom(&mut self, zoom: f32, anchor: Option<egui::Pos2>, view: egui::Rect) {
        let new = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let old = self.zoom;
        if !new.is_finite() || (new - old).abs() < 1e-7 {
            return;
        }
        if let Some(a) = anchor {
            let before = self.page_point(a, view);
            self.zoom = new;
            let c = view.center();
            self.center = before - egui::vec2(a.x - c.x, a.y - c.y) / new;
        } else {
            self.zoom = new;
        }
        self.fit = Fit::Free;
        // Only reachable from single-page zoom actions (toolbar/keys, editable
        // percentage, wheel/pinch); scroll, grid and Flow have their own paths.
        self.remember_pdf_zoom();
    }

    fn zoom_step(&mut self, factor: f32, anchor: Option<egui::Pos2>, view: egui::Rect) {
        self.set_zoom(self.zoom * factor, anchor, view);
    }

    fn current_zoom_display(&self) -> f32 {
        if self.is_multi() {
            self.pane_effective_zoom(self.active_pane())
        } else if self.doc.is_some() {
            self.zoom
        } else {
            1.0
        }
    }

    fn pane_base_zoom(&self, idx: usize) -> f32 {
        if let Some(grid) = &self.last_grid {
            if let Some(&base) = grid.base.get(idx) {
                return base.max(MIN_ZOOM);
            }
        }
        0.25
    }

    fn pane_cell(&self, idx: usize) -> egui::Rect {
        if let Some(grid) = &self.last_grid {
            if let Some(cell) = grid.cells.get(idx) {
                return *cell;
            }
        }
        self.view_rect
    }

    fn pane_max_mult(&self, base: f32) -> f32 {
        MAX_PANE_MULT.min(MAX_ZOOM / base.max(MIN_ZOOM)).max(1.0)
    }

    fn pane_effective_zoom(&self, idx: usize) -> f32 {
        let base = self.pane_base_zoom(idx);
        base * self.pane_zoom[idx].clamp(1.0, self.pane_max_mult(base))
    }

    fn clamp_pane_pan(&mut self, idx: usize, cell: egui::Rect) {
        if idx >= 8 {
            return;
        }
        let base = self.pane_base_zoom(idx);
        let scale = (base * self.pane_zoom[idx]).max(1e-5);
        let start = self.batch_start(self.page);
        let (pw, ph) = self.page_size_of(start + idx);
        let keep = 36.0f32.min(cell.width() * 0.45).min(cell.height() * 0.45);
        let free_x = (cell.width() * 0.5 - keep) / scale;
        let free_y = (cell.height() * 0.5 - keep) / scale;
        self.pane_center[idx].x = self.pane_center[idx].x.clamp(-free_x, pw + free_x);
        self.pane_center[idx].y = self.pane_center[idx].y.clamp(-free_y, ph + free_y);
    }

    fn zoom_pane_by(
        &mut self,
        idx: usize,
        factor: f32,
        anchor: Option<egui::Pos2>,
        ctx: &egui::Context,
    ) {
        if idx >= 8 || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let base = self.pane_base_zoom(idx);
        let old_mult = self.pane_zoom[idx].clamp(1.0, self.pane_max_mult(base));
        let new_mult = (old_mult * factor).clamp(1.0, self.pane_max_mult(base));
        let old_eff = base * old_mult;
        let new_eff = base * new_mult;
        if (new_mult - old_mult).abs() < 1e-6 {
            self.pane_zoom[idx] = new_mult;
            return;
        }
        let cell = self.pane_cell(idx);
        let anchor = anchor.unwrap_or_else(|| cell.center());
        let rel = egui::vec2(anchor.x - cell.center().x, anchor.y - cell.center().y);
        let anchor_page = self.pane_center[idx] + rel / old_eff.max(1e-5);
        self.pane_zoom[idx] = new_mult;
        self.pane_center[idx] = anchor_page - rel / new_eff.max(1e-5);
        self.clamp_pane_pan(idx, cell);
        self.pane_slots[idx].note_interaction(ctx);
    }

    fn set_pane_effective_zoom(
        &mut self,
        idx: usize,
        new_eff: f32,
        anchor: Option<egui::Pos2>,
        ctx: &egui::Context,
    ) {
        if idx >= 8 || !new_eff.is_finite() {
            return;
        }
        let base = self.pane_base_zoom(idx);
        let old_mult = self.pane_zoom[idx].clamp(1.0, self.pane_max_mult(base));
        let new_mult = (new_eff / base).clamp(1.0, self.pane_max_mult(base));
        if (new_mult - old_mult).abs() < 1e-6 {
            self.pane_zoom[idx] = new_mult;
            return;
        }
        let old_eff = base * old_mult;
        let new_scale = base * new_mult;
        let cell = self.pane_cell(idx);
        let anchor = anchor.unwrap_or_else(|| cell.center());
        let rel = egui::vec2(anchor.x - cell.center().x, anchor.y - cell.center().y);
        let anchor_page = self.pane_center[idx] + rel / old_eff.max(1e-5);
        self.pane_zoom[idx] = new_mult;
        self.pane_center[idx] = anchor_page - rel / new_scale.max(1e-5);
        self.clamp_pane_pan(idx, cell);
        self.pane_slots[idx].note_interaction(ctx);
    }

    fn reset_pane_fit(&mut self, idx: usize, ctx: &egui::Context) {
        if idx >= 8 {
            return;
        }
        let start = self.batch_start(self.page);
        let (pw, ph) = self.page_size_of(start + idx);
        self.pane_zoom[idx] = 1.0;
        self.pane_center[idx] = egui::vec2(pw * 0.5, ph * 0.5);
        self.pane_slots[idx].note_interaction(ctx);
    }

    fn reset_all_panes_fit(&mut self, ctx: &egui::Context) {
        let start = self.batch_start(self.page);
        let len = self.batch_len(start);
        for i in 0..len.min(8) {
            self.reset_pane_fit(i, ctx);
        }
        self.multi_drag_pane = None;
    }

    fn fit_active_pane_width(&mut self, ctx: &egui::Context) {
        let idx = self.active_pane();
        let base = self.pane_base_zoom(idx);
        let cell = self.pane_cell(idx);
        let start = self.batch_start(self.page);
        let (pw, ph) = self.page_size_of(start + idx);
        let target = ((cell.width() - 10.0) / pw).max(base);
        let new_mult = (target / base).clamp(1.0, self.pane_max_mult(base));
        self.pane_zoom[idx] = new_mult;
        self.pane_center[idx] = egui::vec2(pw * 0.5, ph * 0.5);
        self.clamp_pane_pan(idx, cell);
        self.pane_slots[idx].note_interaction(ctx);
    }

    /// `fit` applied to the whole viewer. In the grid, Fit page resets all
    /// panes to fit-all and Fit width zooms the active pane to its cell width.
    fn set_fit(
        &mut self,
        fit: Fit,
        view: egui::Rect,
        anchor: Option<egui::Pos2>,
        ctx: &egui::Context,
    ) {
        if self.is_flow() {
            // Flow has no fixed page to fit; both fit actions return to the
            // comfortable default whole-screen zoom for the current columns.
            if fit != Fit::Free {
                self.flow_reset_default_zoom(view, ctx);
            }
            return;
        }
        if self.is_multi() {
            match fit {
                Fit::Page => self.reset_all_panes_fit(ctx),
                Fit::Width => self.fit_active_pane_width(ctx),
                Fit::Free => {}
            }
            return;
        }
        if self.is_scroll() {
            let p = anchor.unwrap_or(view.center());
            let before = self.scroll_anchor(p, view);
            self.fit = fit;
            self.apply_fit(view);
            if let Some((page, fy)) = before {
                let (_, ph) = self.page_size_of(page);
                let top = self.page_tops.get(page).copied().unwrap_or(0.0) * self.zoom
                    + page as f32 * SCROLL_GAP;
                self.scroll_y = view.min.y + top + fy * ph * self.zoom - p.y;
            }
            self.clamp_scroll(view);
            self.slot.note_interaction(ctx);
            if self.refresh_current_page(view) {
                self.record_progress();
            }
        } else {
            self.fit = fit;
            self.apply_fit(view);
            self.clamp_pan(view);
            self.slot.note_interaction(ctx);
            // Explicit Fit page/width or Reset/double-click in single-page
            // viewing: remember the effective percentage even though the live
            // view keeps auto-fitting on later resizes. Resizing itself never
            // calls this, so it cannot overwrite the stored zoom.
            self.remember_pdf_zoom();
        }
    }

    fn reset_zoom(&mut self, view: egui::Rect, ctx: &egui::Context) {
        if self.is_flow() {
            self.flow_reset_default_zoom(view, ctx);
        } else if self.is_multi() {
            self.reset_all_panes_fit(ctx);
        } else if self.is_scroll() {
            self.set_fit(Fit::Width, view, None, ctx);
        } else {
            self.set_fit(Fit::Page, view, None, ctx);
        }
    }

    fn apply_zoom_field(&mut self, new_zoom: f32, view: egui::Rect, ctx: &egui::Context) {
        if self.is_flow() {
            self.flow_set_zoom(new_zoom, view, ctx);
        } else if self.is_multi() {
            let idx = self.active_pane();
            self.set_pane_effective_zoom(idx, new_zoom, None, ctx);
        } else if self.is_scroll() {
            // In continuous scroll the toolbar/field zoom must preserve the
            // passage under the viewport centre, not the top-of-column pixel
            // offset. Otherwise zooming out (e.g. 73% -> 58%) lands on a much
            // later page because every page just became shorter.
            if self.scroll_set_zoom(new_zoom, Some(view.center()), view) {
                self.slot.note_interaction(ctx);
            }
        } else {
            let old = self.zoom;
            self.set_zoom(new_zoom, Some(view.center()), view);
            if (self.zoom - old).abs() > 1e-7 {
                self.slot.note_interaction(ctx);
            }
        }
    }

    fn scale_zoom(&mut self, factor: f32, view: egui::Rect, ctx: &egui::Context) {
        if self.is_flow() {
            if factor.is_finite() && factor > 0.0 {
                self.flow_set_zoom(self.zoom * factor, view, ctx);
            }
        } else if self.is_multi() {
            let idx = self.active_pane();
            self.zoom_pane_by(idx, factor, None, ctx);
        } else if self.is_scroll() {
            if self.scroll_set_zoom(self.zoom * factor, Some(view.center()), view) {
                self.slot.note_interaction(ctx);
            }
        } else {
            let old = self.zoom;
            self.zoom_step(factor, Some(view.center()), view);
            if (self.zoom - old).abs() > 1e-7 {
                self.slot.note_interaction(ctx);
            }
        }
    }

    fn scroll_total(&self) -> f32 {
        let n = self.doc.as_ref().map(|d| d.page_count()).unwrap_or(0);
        if n == 0 {
            return 0.0;
        }
        let (_, last_h) = self.page_size_of(n - 1);
        let last_top = self.page_tops.get(n - 1).copied().unwrap_or(0.0);
        (last_top + last_h) * self.zoom + (n - 1) as f32 * SCROLL_GAP
    }

    fn clamp_scroll(&mut self, view: egui::Rect) {
        let total = self.scroll_total();
        let max = (total - view.height()).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max);
    }

    fn scroll_to_page(&mut self, page: usize) {
        if let Some(doc) = &self.doc {
            let page = page.min(doc.page_count().saturating_sub(1));
            self.page = page;
            self.scroll_y = self.page_tops.get(page).copied().unwrap_or(0.0) * self.zoom
                + page as f32 * SCROLL_GAP;
        }
    }

    fn scroll_page_rect(&self, i: usize, view: egui::Rect, ppp: f32) -> egui::Rect {
        let (pw, ph) = self.page_size_of(i);
        let z = self.zoom;
        let top = view.min.y + self.page_tops[i] * z + i as f32 * SCROLL_GAP - self.scroll_y;
        let x = view.center().x - pw * z * 0.5 + self.center.x * z;
        let min = self.snap(egui::pos2(x, top), ppp);
        egui::Rect::from_min_size(min, egui::vec2(pw * z, ph * z))
    }

    fn visible_pages(&self, view: egui::Rect, ppp: f32) -> Vec<(usize, egui::Rect)> {
        let n = self.doc.as_ref().map(|d| d.page_count()).unwrap_or(0);
        let mut out = Vec::new();
        for i in 0..n {
            let rect = self.scroll_page_rect(i, view, ppp);
            if rect.max.y < view.min.y - 2.0 {
                continue;
            }
            if rect.min.y > view.max.y + 2.0 {
                break;
            }
            out.push((i, rect));
            if out.len() >= 64 {
                break;
            }
        }
        out
    }

    /// Page under a screen position and how far into that page it is (0..1).
    fn scroll_anchor(&self, pos: egui::Pos2, view: egui::Rect) -> Option<(usize, f32)> {
        let n = self.doc.as_ref().map(|d| d.page_count()).unwrap_or(0);
        if n == 0 {
            return None;
        }
        let z = self.zoom;
        let y = pos.y - view.min.y + self.scroll_y;
        for i in 0..n {
            let (_, ph) = self.page_size_of(i);
            let top = self.page_tops.get(i).copied().unwrap_or(0.0) * z + i as f32 * SCROLL_GAP;
            let h = ph * z;
            if y >= top && y < top + h {
                return Some((i, ((y - top) / h).clamp(0.0, 1.0)));
            }
        }
        let (page, fy) = if y <= 0.0 { (0, 0.0) } else { (n - 1, 1.0) };
        Some((page, fy))
    }

    fn refresh_current_page(&mut self, view: egui::Rect) -> bool {
        if let Some((page, _)) = self.scroll_anchor(view.center(), view) {
            if page != self.page {
                self.page = page;
                return true;
            }
        }
        false
    }

    /// Set an absolute zoom in continuous scroll view while keeping the exact
    /// page-space point under `anchor` (cursor, or viewport centre for toolbar
    /// buttons, the text field and keyboard shortcuts) at the same screen
    /// position. Returns true when the zoom or current page changed.
    fn scroll_set_zoom(
        &mut self,
        new_zoom: f32,
        anchor: Option<egui::Pos2>,
        view: egui::Rect,
    ) -> bool {
        let new = new_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let old = self.zoom;
        if !new.is_finite() || (new - old).abs() < 1e-7 {
            return false;
        }
        let pos = anchor.unwrap_or_else(|| view.center());
        let before = self.scroll_anchor(pos, view);
        self.zoom = new;
        self.fit = Fit::Free;
        if let Some((page, fy)) = before {
            let (_, ph) = self.page_size_of(page);
            let z = self.zoom;
            let top =
                self.page_tops.get(page).copied().unwrap_or(0.0) * z + page as f32 * SCROLL_GAP;
            self.scroll_y = view.min.y + top + fy * ph * z - pos.y;
        }
        self.clamp_scroll(view);
        if self.refresh_current_page(view) {
            self.record_progress();
        }
        true
    }

    /// Zoom in scroll view by a factor, keeping the point under `anchor` fixed.
    fn scroll_zoom(&mut self, factor: f32, anchor: Option<egui::Pos2>, view: egui::Rect) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let before = self.zoom;
        let before_page = self.page;
        self.scroll_set_zoom(self.zoom * factor, anchor, view);
        (self.zoom - before).abs() > 1e-7 || self.page != before_page
    }

    /// Re-apply the active fit after the viewer rect changed (window resize,
    /// toolbar collapse/restore, etc). In continuous scroll the passage under
    /// the previous viewport centre is re-projected to the new viewport centre
    /// whenever zoom or height changed, so fit changes never leave `scroll_y`
    /// pointing at a stale pixel offset. Width-only sidebar changes do not
    /// alter the zoom because Fit::Width uses `stable_reader_width`.
    fn scroll_refit_for_view_change(&mut self, old_view: egui::Rect, new_view: egui::Rect) -> bool {
        if !self.is_scroll() || self.fit == Fit::Free {
            return false;
        }
        let Some((page, fy)) = self.scroll_anchor(old_view.center(), old_view) else {
            return false;
        };
        let old_zoom = self.zoom;
        self.apply_fit(new_view);
        let zoom_changed = (self.zoom - old_zoom).abs() > 1e-7;
        let height_changed = (new_view.height() - old_view.height()).abs() > 0.5;
        if zoom_changed || height_changed {
            let (_, ph) = self.page_size_of(page);
            let top = self.page_tops.get(page).copied().unwrap_or(0.0) * self.zoom
                + page as f32 * SCROLL_GAP;
            self.scroll_y = new_view.min.y + top + fy * ph * self.zoom - new_view.center().y;
            self.clamp_scroll(new_view);
            if self.refresh_current_page(new_view) {
                self.record_progress();
            }
            return true;
        }
        false
    }

    // -- Whole-screen Flow reading mode ------------------------------------

    /// Comfortable fitted scale for a column count: larger for the single
    /// continuous page, lighter for parallel columns.
    fn flow_default_zoom_for(&self, columns: usize) -> f32 {
        if columns.clamp(1, 8) <= 1 {
            FLOW_DEFAULT_ZOOM_SINGLE
        } else {
            FLOW_DEFAULT_ZOOM_MULTI
        }
    }

    /// Horizontal outer margin. At 100% Flow width the first and last columns
    /// touch the viewport edges.
    fn flow_side_pad_for(&self) -> f32 {
        FLOW_SIDE_PAD * flow_pad_fraction(self.settings.flow_width)
    }

    /// Vertical outer margin. At 100% Flow width the first row starts at the
    /// top viewport edge and the last row reaches the bottom.
    fn flow_top_pad_for(&self) -> f32 {
        FLOW_TOP_PAD * flow_pad_fraction(self.settings.flow_width)
    }

    /// Readable width cap for one Flow column. At 0% width it is the classic
    /// comfortable 1100-unit cap; increasing width relaxes it linearly toward
    /// the full fitted column measure so every step adds real line length.
    fn flow_max_col_w_for(&self, view: egui::Rect, columns: usize) -> f32 {
        let n = columns.clamp(1, 8) as f32;
        let pad = self.flow_side_pad_for();
        let gutter = flow_gutter_for(self.settings.flow_width);
        let avail = (view.width() - 2.0 * pad - (n - 1.0) * gutter).max(100.0);
        let fit = self.flow_fit_zoom_for(view, columns).max(1e-5);
        let full = avail / (n * fit);
        let cap = FLOW_MAX_COL_W
            + (full - FLOW_MAX_COL_W).max(0.0) * flow_width_fraction(self.settings.flow_width);
        cap.clamp(FLOW_MIN_COL_W, FLOW_FULL_COL_W)
    }

    /// Largest fit scale that still gives every parallel column at least the
    /// minimum readable measure. This caps the baseline, never user zoom.
    fn flow_fit_cap_for(&self, view: egui::Rect, columns: usize) -> f32 {
        let n = columns.clamp(1, 8) as f32;
        let pad = self.flow_side_pad_for();
        let gutter = flow_gutter_for(self.settings.flow_width);
        let avail = (view.width() - 2.0 * pad - (n - 1.0) * gutter).max(1.0);
        (avail / (n * FLOW_MIN_COL_W)).clamp(FLOW_MIN_ZOOM, MAX_ZOOM)
    }

    /// Baseline physical scale used when building a Flow layout. It depends
    /// only on columns and viewport, never on the reader's current zoom.
    fn flow_fit_zoom_for(&self, view: egui::Rect, columns: usize) -> f32 {
        let n = columns.clamp(1, 8);
        let cap = self.flow_fit_cap_for(view, n);
        let wanted = self.flow_default_zoom_for(n);
        if wanted.is_finite() {
            wanted.clamp(FLOW_MIN_ZOOM, cap)
        } else {
            wanted.min(cap)
        }
    }

    /// Camera zoom limits are a fixed magnification range around the fitted
    /// scale. They do not depend on viewport width or column count, so even
    /// eight columns can be magnified freely without changing the layout.
    fn flow_clamp_camera_zoom(&self, fit_zoom: f32, wanted: f32) -> f32 {
        let fit = fit_zoom.max(1e-5);
        let lo = fit * FLOW_MIN_MAGNIFICATION;
        let hi = fit * FLOW_MAX_MAGNIFICATION;
        if wanted.is_finite() {
            wanted.clamp(lo, hi)
        } else {
            fit
        }
    }

    /// Reset is a camera operation: return to this layout's fitted scale and
    /// re-home on the semantic cursor without rebuilding or changing page.
    fn flow_reset_default_zoom(&mut self, view: egui::Rect, ctx: &egui::Context) {
        let columns = flow_effective_columns(self.settings.flow_columns, self.settings.flow_width);
        let Some((layout, fit_zoom, flow_width, cursor)) = self.flow_state.as_ref().map(|st| {
            (
                st.layout.clone(),
                st.fit_zoom,
                st.flow_width,
                st.cursor.clone(),
            )
        }) else {
            self.zoom = self.flow_fit_zoom_for(view, columns);
            self.flow_zoom_custom = false;
            self.flow_wheel_accum = 0.0;
            ctx.request_repaint();
            return;
        };
        self.zoom = fit_zoom;
        if let Some(cursor) = cursor {
            let (row, x, y) = flow_camera_for_pos(
                &layout, fit_zoom, flow_width, view, fit_zoom, cursor.pos, None,
            );
            if let Some(st) = self.flow_state.as_mut() {
                st.row = row;
                st.camera_x = x;
                st.camera_y = y;
            }
        } else {
            let (x, y) = flow_home_camera(&layout, fit_zoom, flow_width, view, fit_zoom);
            if let Some(st) = self.flow_state.as_mut() {
                st.camera_x = x;
                st.camera_y = y;
            }
        }
        self.flow_zoom_custom = false;
        self.flow_wheel_accum = 0.0;
        self.fit = Fit::Free;
        self.slot.note_interaction(ctx);
        ctx.request_repaint();
    }

    /// The leftmost column with a meaningful visible slice in the active
    /// spread. At fit this is column zero; after horizontal panning it is the
    /// column the reader is actually looking at.
    fn flow_reading_column(&self, st: &FlowState, view: egui::Rect) -> usize {
        let layout = &st.layout;
        let n = layout.columns.max(1);
        if n <= 1 || layout.rows == 0 || layout.column_count == 0 {
            return 0;
        }
        let z = self.zoom.max(1e-5);
        let fit = st.fit_zoom.max(1e-5);
        let row = st.row.min(layout.rows.saturating_sub(1));
        let pitch = layout.col_w + flow_gutter_for(st.flow_width) / fit;
        let min_world = st.camera_x;
        let max_world = st.camera_x + view.width() / z;
        let mut chosen = None;
        let mut best = 0usize;
        let mut best_overlap = -1.0f32;
        for c in 0..n {
            if row * n + c >= layout.column_count {
                break;
            }
            let x0 = c as f32 * pitch;
            let x1 = x0 + layout.col_w;
            let overlap = ((x1.min(max_world) - x0.max(min_world)) * z).max(0.0);
            if overlap >= FLOW_READABLE_COL_WIDTH {
                chosen = Some(c);
                break;
            }
            if overlap > best_overlap {
                best_overlap = overlap;
                best = c;
            }
        }
        chosen.unwrap_or(best)
    }

    /// Screen point used as the focal point for toolbar/keyboard zoom: the
    /// reading focus height and, in parallel Flow, the centre of the leftmost
    /// readable column.
    fn flow_reading_focus_screen(&self, st: &FlowState, view: egui::Rect) -> egui::Pos2 {
        let z = self.zoom.max(1e-5);
        let focus_y = view.min.y + view.height() * FLOW_ANCHOR_FRAC;
        if st.layout.columns <= 1 {
            return egui::pos2(view.center().x, focus_y);
        }
        let fit = st.fit_zoom.max(1e-5);
        let c = self.flow_reading_column(st, view);
        let pitch = st.layout.col_w + flow_gutter_for(st.flow_width) / fit;
        let left = view.min.x + (c as f32 * pitch - st.camera_x) * z;
        let center = left + st.layout.col_w * z * 0.5;
        egui::pos2(center.clamp(view.min.x + 1.0, view.max.x - 1.0), focus_y)
    }

    /// Resolve the passage at the current viewport reading focus. This is a
    /// view of the camera; it never mutates state and is used only after a
    /// reading movement, not on pure magnification.
    fn flow_cursor_from_view(&self, st: &FlowState, view: egui::Rect) -> Option<FlowCursor> {
        let layout = &st.layout;
        let n = layout.columns.max(1);
        if layout.rows == 0 || layout.column_count == 0 {
            return None;
        }
        let z = self.zoom.max(1e-5);
        let fit = st.fit_zoom.max(1e-5);
        let focus_y = view.min.y + view.height() * FLOW_ANCHOR_FRAC;
        let (col, y_units) = if n > 1 {
            let row = st.row.min(layout.rows.saturating_sub(1));
            let c = self.flow_reading_column(st, view);
            let global = row * n + c;
            if global >= layout.column_count {
                return None;
            }
            let y = (st.camera_y + (focus_y - view.min.y) / z).clamp(0.0, layout.col_h);
            (global, y)
        } else {
            let pitch = layout.col_h + flow_row_gap_for(st.flow_width) / fit;
            let world_y = st.camera_y + (focus_y - view.min.y) / z;
            let row = ((world_y / pitch.max(1e-5)).floor() as isize)
                .clamp(0, layout.rows.saturating_sub(1) as isize) as usize;
            let y = (world_y - row as f32 * pitch).clamp(0.0, layout.col_h);
            (row.min(layout.column_count.saturating_sub(1)), y)
        };
        let pos = layout.anchor_at(col, y_units)?;
        let token = layout.token_at(col, y_units)?;
        Some(FlowCursor { token, pos })
    }

    /// Screen rectangles for the Flow columns that can intersect `view` at
    /// the current camera. Origins are snapped to physical pixels; multi Flow
    /// emits only the active spread, so an adjacent row can never bleed in.
    fn flow_visible_panes(&self, view: egui::Rect, ppp: f32) -> Vec<PagePane> {
        let Some(st) = self.flow_state.as_ref() else {
            return Vec::new();
        };
        let layout = &st.layout;
        let zoom = self.zoom.max(1e-5);
        let fit = st.fit_zoom.max(1e-5);
        let cw = layout.col_w * zoom;
        let ch = layout.col_h * zoom;
        let gap_x_units = flow_gutter_for(st.flow_width) / fit;
        let row_pitch_units = layout.col_h + flow_row_gap_for(st.flow_width) / fit;
        let rows = layout.rows.max(1);
        let (row_start, row_end) = if layout.columns > 1 {
            // Paged Flow: only the active spread is visible/requested, even
            // when its magnified columns overflow the viewport.
            let row = st.row.min(rows - 1);
            (row, row + 1)
        } else {
            // Continuous Flow: only rows whose vertical extent can intersect
            // the viewport. Avoid walking a whole novel.
            let pitch = row_pitch_units.max(1e-5);
            let visible_top = st.camera_y;
            let visible_bottom = st.camera_y + view.height() / zoom;
            let first =
                ((visible_top / pitch).floor() as isize).clamp(0, rows as isize - 1) as usize;
            let last = (((visible_bottom / pitch).floor() as isize) + 1)
                .clamp(first as isize + 1, rows as isize) as usize;
            (first, last)
        };
        let mut panes = Vec::new();
        for row in row_start..row_end {
            let world_y = if layout.columns > 1 {
                0.0
            } else {
                row as f32 * row_pitch_units
            };
            let top = view.min.y + (world_y - st.camera_y) * zoom;
            if top + ch < view.min.y - 2.0 {
                continue;
            }
            if top > view.max.y + 2.0 {
                break;
            }
            for c in 0..layout.columns.max(1) {
                let col = row * layout.columns + c;
                if col >= layout.column_count {
                    break;
                }
                let world_x = c as f32 * (layout.col_w + gap_x_units);
                let x = view.min.x + (world_x - st.camera_x) * zoom;
                let ideal = egui::Rect::from_min_size(egui::pos2(x, top), egui::vec2(cw, ch));
                // Snap only the origin to a physical pixel. Independent
                // min/max snapping would distort width and gutter spacing.
                let screen = egui::Rect::from_min_size(self.snap(ideal.min, ppp), ideal.size());
                if screen.width() <= 0.5 || screen.height() <= 0.5 {
                    continue;
                }
                let visible = screen.intersect(view);
                if visible.width() <= 0.5 || visible.height() <= 0.5 {
                    continue;
                }
                panes.push(PagePane {
                    page: (FLOW_PAGE_BIT | col as u32) as usize,
                    screen,
                    // Only the viewport slice is visible/requested; magnified
                    // columns extend outside it but never request offscreen tiles.
                    clip: view,
                    zoom,
                    selected: false,
                });
            }
        }
        panes
    }

    /// Recompute the persistent semantic cursor and displayed source page
    /// after a reading movement (scroll, drag, turn, jump).
    fn flow_sync_cursor_from_view(&mut self, view: egui::Rect) {
        let Some(st) = self.flow_state.as_ref() else {
            return;
        };
        let Some(cursor) = self.flow_cursor_from_view(st, view) else {
            return;
        };
        let count = self.doc.as_ref().map(|d| d.page_count()).unwrap_or(0);
        if let Some(st) = self.flow_state.as_mut() {
            if st.cursor.as_ref() != Some(&cursor) {
                st.cursor = Some(cursor.clone());
            }
        }
        if count > 0 {
            let page = cursor.pos.source_page.min(count - 1);
            if page != self.page {
                self.page = page;
                self.record_progress();
            }
        }
    }

    /// Move the semantic cursor to a known layout position and place it under
    /// the reading focus. This is used by jumps, anchors and the scrubber.
    fn flow_place_cursor(
        &mut self,
        view: egui::Rect,
        token: String,
        pos: FlowPos,
        target_y: Option<f32>,
    ) -> bool {
        let Some((layout, fit_zoom, flow_width, zoom, count)) =
            self.flow_state.as_ref().map(|st| {
                (
                    st.layout.clone(),
                    st.fit_zoom,
                    st.flow_width,
                    self.zoom,
                    self.doc.as_ref().map(|d| d.page_count()).unwrap_or(0),
                )
            })
        else {
            return false;
        };
        let (row, x, y) =
            flow_camera_for_pos(&layout, fit_zoom, flow_width, view, zoom, pos, target_y);
        if let Some(st) = self.flow_state.as_mut() {
            st.row = row;
            st.camera_x = x;
            st.camera_y = y;
            st.cursor = Some(FlowCursor { token, pos });
        }
        if count > 0 {
            self.page = pos.source_page.min(count - 1);
        }
        self.flow_wheel_accum = 0.0;
        self.record_progress();
        true
    }

    /// Rebuild the Flow layout for a real structural change (viewport,
    /// columns, Flow width or typography). Zoom only chooses the
    /// camera scale, never the layout measure. The supplied canonical token is
    /// restored in the new layout; otherwise the target/source page is used.
    fn flow_reflow(
        &mut self,
        view: egui::Rect,
        cursor_token: Option<String>,
        target_page: Option<usize>,
    ) -> bool {
        let Some(doc) = self.doc.clone() else {
            return false;
        };
        if !doc.supports_flow() || view.width() < 60.0 || view.height() < 60.0 {
            return false;
        }
        let flow_width = self.settings.flow_width.clamp(0, 100);
        let columns = flow_effective_columns(self.settings.flow_columns, flow_width);
        let fit_zoom = self.flow_fit_zoom_for(view, columns);
        // Default mode stays fitted. A reader who explicitly zoomed keeps the
        // physical type size, clamped only to the fixed camera magnification
        // range around the new fit baseline.
        self.zoom = if self.flow_zoom_custom {
            self.flow_clamp_camera_zoom(fit_zoom, self.zoom)
        } else {
            fit_zoom
        };
        let zoom = self.zoom;
        let side_pad_screen = self.flow_side_pad_for();
        let top_pad_screen = self.flow_top_pad_for();
        let gutter = flow_gutter_for(flow_width);
        let avail =
            (view.width() - 2.0 * side_pad_screen - (columns.saturating_sub(1)) as f32 * gutter)
                .max(1.0);
        let col_w = (avail / (columns as f32 * fit_zoom))
            .clamp(FLOW_MIN_COL_W, self.flow_max_col_w_for(view, columns));
        let col_h = ((view.height() - 2.0 * top_pad_screen) / fit_zoom).clamp(100.0, 40_000.0);
        let Some(layout) = doc.make_flow_layout(col_w, col_h, columns).map(Arc::new) else {
            return false;
        };
        doc.set_flow_layout(Some(layout.clone()));
        // Only a real layout change invalidates rasterized tiles and jobs.
        self.epoch = self.epoch.wrapping_add(1);
        self.pool.clear();
        self.tiles.clear();
        self.slot.reset();

        let requested_token = cursor_token.filter(|tok| !tok.is_empty());
        let resolved = requested_token.as_deref().and_then(|tok| {
            layout.locate_anchor(tok).map(|pos| FlowCursor {
                token: tok.to_string(),
                pos,
            })
        });
        let cursor = resolved.or_else(|| {
            let page = target_page.unwrap_or(self.page);
            layout.locate_page(page).and_then(|pos| {
                layout
                    .token_at(pos.column, pos.y)
                    .map(|token| FlowCursor { token, pos })
            })
        });
        let (row, camera_x, camera_y) = if let Some(c) = cursor.as_ref() {
            flow_camera_for_pos(&layout, fit_zoom, flow_width, view, zoom, c.pos, None)
        } else {
            let (x, y) = flow_home_camera(&layout, fit_zoom, flow_width, view, zoom);
            (0, x, y)
        };
        let count = doc.page_count();
        if let Some(c) = cursor.as_ref() {
            if count > 0 {
                self.page = c.pos.source_page.min(count - 1);
            }
        } else if let Some(page) = target_page {
            if count > 0 {
                self.page = page.min(count - 1);
            }
        }
        self.flow_state = Some(FlowState {
            layout,
            fit_zoom,
            columns,
            view_width: view.width(),
            view_height: view.height(),
            flow_width,
            camera_x,
            camera_y,
            row,
            cursor,
        });
        self.flow_wheel_accum = 0.0;
        self.fit = Fit::Free;
        self.record_progress();
        true
    }

    /// Called once per viewer frame before input. Only real layout inputs
    /// trigger a rebuild; pure zoom and panning never enter flow_reflow.
    fn flow_update(&mut self, view: egui::Rect, _ctx: &egui::Context, _now: Instant) {
        if !self.flow || !self.doc.as_ref().is_some_and(|d| d.supports_flow()) {
            return;
        }
        let effective_flow_width = self.settings.flow_width.clamp(0, 100);
        let columns = flow_effective_columns(self.settings.flow_columns, effective_flow_width);
        let anchor = self.current_epub_anchor();
        let Some((columns_before, flow_width_before, width_before, height_before, stored_token)) =
            self.flow_state.as_ref().map(|st| {
                (
                    st.columns,
                    st.flow_width,
                    st.view_width,
                    st.view_height,
                    st.cursor.as_ref().map(|c| c.token.clone()),
                )
            })
        else {
            if view.width() >= 60.0 && view.height() >= 60.0 {
                self.flow_reflow(view, None, Some(self.page));
            }
            return;
        };
        let shape_changed = columns != columns_before
            || effective_flow_width != flow_width_before
            || (view.width() - width_before).abs() > 0.5
            || (view.height() - height_before).abs() > 0.5;
        if shape_changed && view.width() >= 60.0 && view.height() >= 60.0 {
            self.flow_reflow(view, anchor.or(stored_token), Some(self.page));
        }
    }

    /// Focal-point camera zoom. Nothing here rebuilds a layout or clears tile
    /// caches/epoch; only `self.zoom` and the camera change. The semantic
    /// cursor and source page stay put until a reading movement.
    fn flow_zoom_at(
        &mut self,
        new_zoom: f32,
        focal: Option<egui::Pos2>,
        view: egui::Rect,
        ctx: &egui::Context,
    ) {
        if !self.is_flow() {
            return;
        }
        let Some((layout, fit_zoom, flow_width, old_camera_x, old_camera_y, old_zoom)) =
            self.flow_state.as_ref().map(|st| {
                (
                    st.layout.clone(),
                    st.fit_zoom,
                    st.flow_width,
                    st.camera_x,
                    st.camera_y,
                    self.zoom,
                )
            })
        else {
            if new_zoom.is_finite() {
                self.zoom = new_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
                self.flow_zoom_custom = true;
                ctx.request_repaint();
            }
            return;
        };
        let target = self.flow_clamp_camera_zoom(fit_zoom, new_zoom);
        let old = old_zoom.max(1e-5);
        if (target - old_zoom).abs() < 1e-6 {
            return;
        }
        let focal = focal.unwrap_or_else(|| {
            self.flow_state
                .as_ref()
                .map(|st| self.flow_reading_focus_screen(st, view))
                .unwrap_or_else(|| view.center())
        });
        let world_x = old_camera_x + (focal.x - view.min.x) / old;
        let world_y = old_camera_y + (focal.y - view.min.y) / old;
        let proposed_x = world_x - (focal.x - view.min.x) / target;
        let proposed_y = world_y - (focal.y - view.min.y) / target;
        let (camera_x, camera_y) = flow_clamp_camera(
            &layout, fit_zoom, flow_width, view, target, proposed_x, proposed_y,
        );
        self.zoom = target;
        if let Some(st) = self.flow_state.as_mut() {
            st.camera_x = camera_x;
            st.camera_y = camera_y;
        }
        self.flow_zoom_custom = true;
        self.fit = Fit::Free;
        self.slot.note_interaction(ctx);
        ctx.request_repaint();
    }

    /// Toolbar/keyboard zoom uses the currently visible reading focus so the
    /// passage the reader is looking at stays under the eye.
    fn flow_set_zoom(&mut self, new_zoom: f32, view: egui::Rect, ctx: &egui::Context) {
        self.flow_zoom_at(new_zoom, None, view, ctx);
    }

    fn flow_announce_paging(&mut self, columns: usize) {
        if columns > 1 {
            self.notify(format!(
                "Flow · {columns} columns — turn pages with Left/Right, PgUp/PgDn, wheel or edge buttons."
            ));
        }
    }

    fn set_flow_columns(&mut self, wanted: usize, ctx: &egui::Context) {
        let n = wanted.clamp(1, 8);
        if n == self.settings.flow_columns {
            return;
        }
        self.clear_selection();
        let view = self.view_rect;
        let token = self.current_epub_anchor();
        self.settings.flow_columns = n;
        self.mark_settings_changed(Instant::now());
        self.flow_wheel_accum = 0.0;
        if self.is_flow() && self.flow_state.is_some() {
            self.flow_reflow(view, token, Some(self.page));
            let shown = flow_effective_columns(n, self.settings.flow_width);
            if shown > 1 {
                self.flow_announce_paging(shown);
            }
        }
        ctx.request_repaint();
    }

    /// True when the current camera can move on either axis at this zoom.
    /// At fit a spread is wholly visible, so dragging does nothing.
    fn flow_can_pan(&self, view: egui::Rect) -> bool {
        let Some(st) = self.flow_state.as_ref() else {
            return false;
        };
        let (min_x, max_x, min_y, max_y) =
            flow_camera_limits(&st.layout, st.fit_zoom, st.flow_width, view, self.zoom);
        max_x - min_x > 0.01 || max_y - min_y > 0.01
    }

    /// Move content by a screen-space delta (positive moves content right/
    /// down, following a drag). Returns the actually applied screen delta
    /// after camera clamping, which lets paged wheel handling measure how much
    /// travel reached the page edge.
    fn flow_pan_by(&mut self, screen_dx: f32, screen_dy: f32, view: egui::Rect) -> egui::Vec2 {
        let Some((layout, fit_zoom, flow_width, old_x, old_y, zoom)) =
            self.flow_state.as_ref().map(|st| {
                (
                    st.layout.clone(),
                    st.fit_zoom,
                    st.flow_width,
                    st.camera_x,
                    st.camera_y,
                    self.zoom,
                )
            })
        else {
            return egui::Vec2::ZERO;
        };
        let z = zoom.max(1e-5);
        let proposed_x = old_x - screen_dx / z;
        let proposed_y = old_y - screen_dy / z;
        let (new_x, new_y) = flow_clamp_camera(
            &layout, fit_zoom, flow_width, view, zoom, proposed_x, proposed_y,
        );
        let applied = egui::vec2((old_x - new_x) * z, (old_y - new_y) * z);
        if applied.x.abs() + applied.y.abs() <= 1e-4 {
            return egui::Vec2::ZERO;
        }
        self.clear_selection();
        if let Some(st) = self.flow_state.as_mut() {
            st.camera_x = new_x;
            st.camera_y = new_y;
        }
        self.flow_sync_cursor_from_view(view);
        applied
    }

    /// Single-column Flow scrolls/keys move the continuous camera down/up by
    /// a screen-point delta. Paged Flow keeps its whole-spread turn semantics.
    fn flow_scroll_by(&mut self, delta: f32) {
        self.clear_selection();
        let paged = self
            .flow_state
            .as_ref()
            .is_some_and(|st| st.layout.columns > 1)
            || flow_effective_columns(self.settings.flow_columns, self.settings.flow_width) > 1;
        if paged {
            if delta.abs() > 0.001 {
                self.flow_turn_spread(if delta > 0.0 { 1 } else { -1 });
            }
            return;
        }
        let view = self.view_rect;
        let Some((layout, fit_zoom, flow_width, old_x, old_y, zoom)) =
            self.flow_state.as_ref().map(|st| {
                (
                    st.layout.clone(),
                    st.fit_zoom,
                    st.flow_width,
                    st.camera_x,
                    st.camera_y,
                    self.zoom,
                )
            })
        else {
            return;
        };
        let z = zoom.max(1e-5);
        let proposed_y = old_y + delta / z;
        let (new_x, new_y) =
            flow_clamp_camera(&layout, fit_zoom, flow_width, view, zoom, old_x, proposed_y);
        if let Some(st) = self.flow_state.as_mut() {
            st.camera_x = new_x;
            st.camera_y = new_y;
        }
        self.flow_wheel_accum = 0.0;
        self.flow_sync_cursor_from_view(view);
    }

    fn flow_current_row(&self) -> Option<(usize, usize, f32)> {
        let st = self.flow_state.as_ref()?;
        let rows = st.layout.rows.max(1);
        let pitch_units = st.layout.col_h + flow_row_gap_for(st.flow_width) / st.fit_zoom.max(1e-5);
        let stride = pitch_units * self.zoom;
        if !stride.is_finite() || stride <= 0.0 {
            return None;
        }
        Some((st.row.min(rows - 1), rows, stride))
    }

    /// Start a known spread at its top-left/home camera and first block. This
    /// is shared by paged turns and the scrubber.
    fn flow_goto_row(&mut self, target: usize, view: egui::Rect) -> bool {
        let Some((layout, fit_zoom, flow_width, zoom, rows, current)) =
            self.flow_state.as_ref().map(|st| {
                (
                    st.layout.clone(),
                    st.fit_zoom,
                    st.flow_width,
                    self.zoom,
                    st.layout.rows.max(1),
                    st.row.min(st.layout.rows.max(1).saturating_sub(1)),
                )
            })
        else {
            return false;
        };
        let target = target.min(rows.saturating_sub(1));
        if target == current {
            self.flow_wheel_accum = 0.0;
            return false;
        }
        let (x, y) = flow_home_camera(&layout, fit_zoom, flow_width, view, zoom);
        let n = layout.columns.max(1);
        let global = target
            .saturating_mul(n)
            .min(layout.column_count.saturating_sub(1));
        let cursor = layout.anchor_at(global, 0.0).and_then(|pos| {
            layout
                .token_at(global, 0.0)
                .map(|token| FlowCursor { token, pos })
        });
        let count = self.doc.as_ref().map(|d| d.page_count()).unwrap_or(0);
        if let Some(st) = self.flow_state.as_mut() {
            st.row = target;
            st.camera_x = x;
            st.camera_y = y;
            st.cursor = cursor.clone();
        }
        if let Some(c) = cursor {
            if count > 0 {
                self.page = c.pos.source_page.min(count - 1);
            }
        }
        self.flow_wheel_accum = 0.0;
        self.record_progress();
        true
    }

    /// Paged Flow (2..=8 parallel columns): move exactly one whole spread.
    /// A magnified spread starts at its top-left next time; zoom is preserved.
    fn flow_turn_spread(&mut self, dir: isize) {
        let view = self.view_rect;
        let Some((row, rows, _)) = self.flow_current_row() else {
            return;
        };
        let target = (row as isize + dir).clamp(0, rows as isize - 1) as usize;
        if target == row {
            self.flow_wheel_accum = 0.0;
            return;
        }
        self.flow_goto_row(target, view);
    }

    fn flow_jump_to_page(&mut self, target: usize) {
        self.clear_selection();
        let Some(doc) = self.doc.clone() else { return };
        let count = doc.page_count();
        if count == 0 {
            return;
        }
        let target = target.min(count - 1);
        let view = self.view_rect;
        if self.flow_state.is_none() {
            self.flow_reflow(view, None, Some(target));
            return;
        }
        let Some((layout, pos)) = self
            .flow_state
            .as_ref()
            .map(|st| (st.layout.clone(), st.layout.locate_page(target)))
        else {
            return;
        };
        if let Some(pos) = pos {
            if let Some(token) = layout.token_at(pos.column, pos.y) {
                self.flow_place_cursor(view, token, pos, None);
                return;
            }
        }
        self.page = target;
        self.record_progress();
    }

    fn enter_flow(&mut self, ctx: &egui::Context) {
        let Some(doc) = self.doc.as_ref() else { return };
        if !doc.supports_flow() {
            self.notify("Flow mode is available for reflowable EPUB books.");
            return;
        }
        if self.flow {
            return;
        }
        self.flow = true;
        self.scroll = false;
        self.flow_state = None;
        self.flow_wheel_accum = 0.0;
        self.pending_scroll_page = None;
        self.multi_drag_pane = None;
        self.last_grid = None;
        let view = self.view_rect;
        let cols = flow_effective_columns(self.settings.flow_columns, self.settings.flow_width);
        self.zoom = self.flow_fit_zoom_for(view, cols);
        self.flow_zoom_custom = false;
        self.fit = Fit::Free;
        self.slot.reset();
        self.flow_announce_paging(cols);
        ctx.request_repaint();
    }

    fn clear_flow_state(&mut self) {
        if let Some(doc) = self.doc.as_ref() {
            doc.set_flow_layout(None);
        }
        self.flow = false;
        self.flow_state = None;
        self.flow_wheel_accum = 0.0;
        self.epoch = self.epoch.wrapping_add(1);
        self.pool.clear();
        self.tiles.clear();
        self.slot.reset();
    }

    /// Plain/horizontal wheel handling for paged Flow. Vertical wheel travel
    /// first pans the magnified active spread; only travel that reaches an edge
    /// (or all travel when the spread already fits) accumulates toward a
    /// whole-spread turn. Horizontal trackpad/Shift-wheel travel pans x only.
    fn flow_paged_wheel(
        &mut self,
        wheel: f32,
        wheel_x: f32,
        shift: bool,
        view: egui::Rect,
        speed: f32,
    ) {
        self.clear_selection();
        let mut panned = false;
        if shift && wheel.abs() > 0.01 {
            let applied = self.flow_pan_by(wheel * speed, 0.0, view);
            panned |= applied.x.abs() > 0.0001;
        } else {
            if wheel_x.abs() > 0.01 {
                let applied = self.flow_pan_by(wheel_x * speed, 0.0, view);
                panned |= applied.x.abs() > 0.0001;
            }
            if wheel.abs() > 0.01 {
                let applied = self.flow_pan_by(0.0, wheel * speed, view);
                panned |= applied.y.abs() > 0.0001;
                let consumed_wheel = applied.y / speed;
                let residual = wheel - consumed_wheel;
                if residual.abs() > 0.01 {
                    if self.flow_wheel_accum != 0.0
                        && self.flow_wheel_accum.signum() != residual.signum()
                    {
                        self.flow_wheel_accum = 0.0;
                    }
                    self.flow_wheel_accum += residual;
                    if self.flow_wheel_accum <= -FLOW_WHEEL_TURN {
                        self.flow_turn_spread(1);
                    } else if self.flow_wheel_accum >= FLOW_WHEEL_TURN {
                        self.flow_turn_spread(-1);
                    }
                } else if panned {
                    self.flow_wheel_accum = 0.0;
                }
            } else if panned {
                self.flow_wheel_accum = 0.0;
            }
        }
        if shift && !panned {
            self.flow_wheel_accum = 0.0;
        }
    }

    fn flow_input(&mut self, response: &egui::Response, view: egui::Rect, ctx: &egui::Context) {
        let hovered = response.hovered();
        let pointer = ctx.input(|i| i.pointer.hover_pos()).filter(|_| hovered);
        let press_origin = ctx.input(|i| i.pointer.press_origin());
        let suppress = self.pointer_suppressed(view, press_origin);
        let hit_hover = pointer
            .map(|p| self.overlay_hit(view, p))
            .unwrap_or(OverlayHit::None);
        let over_overlay = hit_hover != OverlayHit::None;
        let mut wheel = 0.0f32;
        let mut wheel_x = 0.0f32;
        let mut pinch = 1.0f32;
        let mut command = false;
        let mut shift = false;
        if hovered && !over_overlay {
            ctx.input(|i| {
                wheel = i.raw_scroll_delta.y;
                wheel_x = i.raw_scroll_delta.x;
                pinch = i.zoom_delta();
                command = i.modifiers.command || i.modifiers.ctrl;
                shift = i.modifiers.shift;
            });
        }
        let mut zoom_gesture = false;
        if self.selection_drag.is_none() && (pinch - 1.0).abs() > 0.001 {
            self.flow_zoom_at(self.zoom * pinch, pointer, view, ctx);
            zoom_gesture = true;
        } else if self.selection_drag.is_none() && command && wheel.abs() > 0.01 {
            // Ctrl/Command + wheel zooms about the pointer, never pages.
            let factor = (wheel * 0.0022).exp();
            self.flow_zoom_at(self.zoom * factor, pointer, view, ctx);
            zoom_gesture = true;
        }
        if self.selection_drag.is_none()
            && !zoom_gesture
            && (wheel.abs() > 0.01 || wheel_x.abs() > 0.01)
        {
            let speed = self.settings.scroll_speed.clamp(0.25, 5.0);
            let paged = self
                .flow_state
                .as_ref()
                .is_some_and(|st| st.layout.columns > 1)
                || flow_effective_columns(self.settings.flow_columns, self.settings.flow_width) > 1;
            if paged {
                self.flow_paged_wheel(wheel, wheel_x, shift, view, speed);
            } else if shift && wheel.abs() > 0.01 {
                self.flow_pan_by(wheel * speed, 0.0, view);
            } else {
                if wheel_x.abs() > 0.01 {
                    self.flow_pan_by(wheel_x * speed, 0.0, view);
                }
                if wheel.abs() > 0.01 {
                    self.flow_pan_by(0.0, wheel * speed, view);
                }
            }
            ctx.request_repaint();
        }
        let ppp = ctx.pixels_per_point().max(0.1);
        if response.drag_started() && !suppress {
            if let Some(pos) = press_origin.or(pointer) {
                self.begin_drag_gesture(ctx, view, pos, ppp);
            }
        }
        if response.dragged() && !suppress {
            if self.selection_drag.is_some() {
                if let Some(pos) = response.interact_pointer_pos() {
                    self.update_selection_drag(ctx, pos);
                }
            } else if self.drag_pan {
                let delta = response.drag_delta();
                if delta.length_sq() > 0.0 {
                    let applied = self.flow_pan_by(delta.x, delta.y, view);
                    if applied.length_sq() > 1e-6 {
                        self.flow_wheel_accum = 0.0;
                        ctx.request_repaint();
                    }
                }
            }
        }
        if response.drag_stopped() {
            self.end_drag_gesture();
        }
        if self.viewer_double_clicked(response, view, ctx) {
            self.flow_reset_default_zoom(view, ctx);
        } else if response.clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                if self.overlay_hit(view, pos) == OverlayHit::None {
                    self.clear_selection();
                }
                self.handle_overlay_click(view, pos);
            }
        }
        let can_pan = self.flow_can_pan(view);
        let selecting = self.selection_drag.is_some();
        let pan_drag = self.drag_pan && response.dragged() && !suppress;
        let defaults_pan = self.drag_defaults_to_pan(ctx);
        let fallback = if hit_hover == OverlayHit::None && pan_drag && can_pan {
            egui::CursorIcon::Grabbing
        } else if hit_hover == OverlayHit::None && selecting {
            egui::CursorIcon::Text
        } else if hit_hover == OverlayHit::None
            && !defaults_pan
            && hovered
            && !over_overlay
            && pointer.is_some_and(|p| self.pointer_over_text(view, p, ppp))
        {
            egui::CursorIcon::Text
        } else if hit_hover == OverlayHit::None
            && can_pan
            && (self.drag_pan || defaults_pan)
            && hovered
            && !over_overlay
        {
            egui::CursorIcon::Grab
        } else {
            egui::CursorIcon::Default
        };
        if let Some(pos) = pointer {
            self.set_overlay_cursor(ctx, self.overlay_hit(view, pos), fallback);
        } else if self.scrubber.is_dragging() {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        }
    }

    fn set_view_mode(&mut self, scroll: bool, ctx: &egui::Context) {
        let was_flow = self.is_flow();
        let was_multi = self.is_multi();
        if !was_multi && !was_flow && self.scroll == scroll {
            return;
        }
        self.clear_selection();
        // Leaving single-page viewing ends the context whose zoom is remembered.
        self.flush_pdf_zoom();
        if was_flow {
            self.clear_flow_state();
        }
        if was_multi || was_flow {
            self.settings.pages_per_view = 1;
            self.mark_settings_changed(Instant::now());
        }
        self.scroll = scroll;
        self.pages_mode_reset();
        if scroll {
            self.pending_scroll_page = Some(self.page);
            self.fit = Fit::Width;
        } else {
            self.pending_scroll_page = None;
            self.fit = Fit::Page;
            let (pw, ph) = self.page_size();
            self.center = egui::vec2(pw * 0.5, ph * 0.5);
        }
        self.center.x = if scroll { 0.0 } else { self.center.x };
        self.zoom = 1.0;
        self.view_size = egui::Vec2::ZERO;
        self.slot.reset();
        self.multi_drag_pane = None;
        ctx.request_repaint();
    }

    fn pages_mode_reset(&mut self) {
        self.slot.reset();
        self.pending_scroll_page = None;
        self.view_size = egui::Vec2::ZERO;
        self.search_focus = false;
    }

    fn set_pages_per_view(&mut self, wanted: usize, ctx: &egui::Context) {
        if self.is_flow() {
            self.set_flow_columns(wanted, ctx);
            return;
        }
        let new_n = wanted.clamp(1, 8);
        let old_n = self.settings.pages_per_view;
        if new_n == old_n {
            return;
        }
        self.clear_selection();
        // Switching from the single page to the grid leaves single-page
        // viewing; persist any pending zoom first.
        self.flush_pdf_zoom();
        if old_n == 1 && new_n > 1 {
            self.settings.pages_per_view = new_n;
            self.reset_panes_for_current_batch();
            self.multi_drag_pane = None;
            self.last_grid = None;
        } else if old_n > 1 && new_n == 1 {
            self.settings.pages_per_view = 1;
            self.multi_drag_pane = None;
            self.last_grid = None;
            self.slot.reset();
            self.zoom = 1.0;
            self.fit = if self.scroll { Fit::Width } else { Fit::Page };
            if self.scroll {
                self.pending_scroll_page = Some(self.page);
            } else {
                self.pending_scroll_page = None;
                let (pw, ph) = self.page_size();
                self.center = egui::vec2(pw * 0.5, ph * 0.5);
            }
            self.view_size = egui::Vec2::ZERO;
        } else {
            self.settings.pages_per_view = new_n;
            self.reset_panes_for_current_batch();
            self.multi_drag_pane = None;
            self.last_grid = None;
        }
        self.mark_settings_changed(Instant::now());
        ctx.request_repaint();
    }

    fn goto(&mut self, target: isize) {
        let Some(doc) = self.doc.as_ref() else { return };
        let count = doc.page_count() as isize;
        if count <= 0 {
            return;
        }
        let target = target.clamp(0, count - 1) as usize;
        self.clear_selection();
        if self.is_flow() {
            self.flow_jump_to_page(target);
            return;
        } else if self.is_multi() {
            let old_batch = self.batch_start(self.page);
            self.page = target;
            if self.batch_start(target) != old_batch {
                self.reset_panes_for_current_batch();
            }
            self.multi_drag_pane = None;
        } else if self.is_scroll() {
            self.scroll_to_page(target);
        } else {
            if target != self.page {
                self.page = target;
                let (pw, ph) = self.page_size_of(target);
                self.center = egui::vec2(pw * 0.5, ph * 0.5);
            }
        }
        self.record_progress();
    }

    /// Previous/next page in paged modes, or previous/next batch in the grid.
    fn turn(&mut self, dir: isize) {
        let Some(doc) = self.doc.as_ref() else { return };
        let count = doc.page_count() as isize;
        if count <= 0 {
            return;
        }
        self.clear_selection();
        if self.is_flow() {
            let step = (self.view_rect.height() * 0.86).max(120.0);
            self.flow_scroll_by(dir as f32 * step);
            return;
        } else if self.is_multi() {
            let start = self.batch_start(self.page) as isize;
            let step = self.per_view() as isize;
            let target = start + dir * step;
            if target < 0 || target >= count {
                return;
            }
            let old_batch = start as usize;
            self.page = target as usize;
            if self.batch_start(self.page) != old_batch {
                self.reset_panes_for_current_batch();
            }
            self.multi_drag_pane = None;
            self.record_progress();
        } else {
            self.goto(self.page as isize + dir);
        }
    }

    fn can_turn(&self, dir: isize) -> bool {
        let Some(doc) = self.doc.as_ref() else {
            return false;
        };
        let count = doc.page_count() as isize;
        if count <= 0 {
            return false;
        }
        if self.is_flow() {
            let Some(st) = self.flow_state.as_ref() else {
                return true;
            };
            if st.layout.columns > 1 {
                let rows = st.layout.rows.max(1) as isize;
                let row = (st.row as isize).clamp(0, rows - 1);
                return if dir < 0 { row > 0 } else { row + 1 < rows };
            }
            let (_, _, min_y, max_y) = flow_camera_limits(
                &st.layout,
                st.fit_zoom,
                st.flow_width,
                self.view_rect,
                self.zoom,
            );
            if max_y < min_y + 0.5 {
                return false;
            }
            if dir < 0 {
                st.camera_y > min_y + 0.5
            } else {
                st.camera_y < max_y - 0.5
            }
        } else if self.is_multi() {
            let start = self.batch_start(self.page) as isize;
            let target = start + dir * self.per_view() as isize;
            target >= 0 && target < count
        } else {
            let target = self.page as isize + dir;
            target >= 0 && target < count
        }
    }

    /// Jump from the contents panel, notes or bookmarks.
    fn go_to_document_page(&mut self, target: usize, ctx: &egui::Context) {
        let Some(doc) = self.doc.clone() else { return };
        let count = doc.page_count();
        if count == 0 {
            return;
        }
        self.clear_selection();
        let target = target.min(count - 1);
        if self.is_flow() {
            self.flow_jump_to_page(target);
            return;
        } else if self.is_multi() {
            self.page = target;
            self.reset_panes_for_current_batch();
        } else if self.is_scroll() {
            self.page = target;
            self.scroll_to_page(target);
            self.clamp_scroll(self.view_rect);
        } else {
            let is_pdf = doc.kind == crate::book::Kind::Pdf;
            let (pw, ph) = self.page_size_of(target);
            self.page = target;
            if is_pdf && self.fit == Fit::Free {
                // A zoomed/first-opened PDF keeps the reader's chosen scale
                // when jumping from Contents, Notes or Bookmarks.
                self.center = Self::pdf_home_center(self.view_rect, pw, ph, self.zoom);
                self.slot.note_interaction(ctx);
                self.clamp_pan(self.view_rect);
            } else {
                self.fit = Fit::Page;
                self.center = egui::vec2(pw * 0.5, ph * 0.5);
                self.apply_fit(self.view_rect);
                self.slot.note_interaction(ctx);
                self.clamp_pan(self.view_rect);
            }
        }
        self.record_progress();
    }

    fn handle_doc_jump(&mut self, jump: DocJump, ctx: &egui::Context) {
        if jump.kind == JumpKind::Contents || !self.doc.as_ref().is_some_and(|d| d.supports_flow())
        {
            self.go_to_document_page(jump.page, ctx);
            return;
        }
        let mut restored_layout = false;
        if let Some(saved) = jump.typography.as_ref() {
            let current = SavedTypography::from_font_settings(&self.settings.font);
            if *saved != current {
                saved.apply_to(&mut self.settings.font);
                self.mark_settings_changed(Instant::now());
                // Restore the note/bookmark's typography first, then relocate
                // its semantic passage in that layout.
                self.apply_typography_at(jump.anchor.clone(), Some(jump.page), ctx);
                restored_layout = true;
            }
        }
        if !restored_layout {
            if let Some(token) = jump.anchor.as_deref() {
                if self.navigate_to_anchor(token, Some(jump.page), ctx) {
                    return;
                }
            }
            self.go_to_document_page(jump.page, ctx);
        }
    }

    /// Navigate to a canonical EPUB anchor in whatever reading mode is active.
    /// Returns false if the token cannot be resolved in the current book/layout.
    fn navigate_to_anchor(
        &mut self,
        token: &str,
        fallback_page: Option<usize>,
        ctx: &egui::Context,
    ) -> bool {
        let Some(doc) = self.doc.clone() else {
            return false;
        };
        if !doc.supports_flow() || doc.page_count() == 0 {
            return false;
        }
        self.clear_selection();
        let count = doc.page_count();
        let view = self.view_rect;
        if self.is_flow() {
            if self.flow_state.is_none() {
                let target = fallback_page.unwrap_or(self.page).min(count - 1);
                self.flow_reflow(view, None, Some(target));
            }
            let Some(pos) = self
                .flow_state
                .as_ref()
                .and_then(|st| st.layout.locate_anchor(token))
            else {
                return false;
            };
            if !self.flow_place_cursor(view, token.to_string(), pos, None) {
                return false;
            }
            ctx.request_repaint();
            return true;
        }
        let Some(loc) = doc.locate_anchor_fixed(token) else {
            return false;
        };
        let page = loc.page.min(count - 1);
        if self.is_multi() {
            self.page = page;
            self.reset_panes_for_current_batch();
            self.record_progress();
            ctx.request_repaint();
            return true;
        }
        if self.is_scroll() {
            self.page = page;
            let top = self.page_tops.get(page).copied().unwrap_or(0.0) * self.zoom
                + page as f32 * SCROLL_GAP;
            self.scroll_y = view.min.y + top + loc.y * self.zoom - view.center().y;
            self.clamp_scroll(view);
            self.refresh_current_page(view);
            self.record_progress();
            self.slot.note_interaction(ctx);
            ctx.request_repaint();
            return true;
        }
        // Single page: show the page that now holds the anchored passage.
        self.page = page;
        self.fit = Fit::Page;
        let (pw, ph) = self.page_size_of(page);
        self.center = egui::vec2(pw * 0.5, ph * 0.5);
        self.apply_fit(view);
        self.slot.note_interaction(ctx);
        self.record_progress();
        ctx.request_repaint();
        true
    }

    // -- control recognition ------------------------------------------------

    fn view_progress(&self, bounds: egui::Rect) -> f32 {
        let Some(doc) = self.doc.as_ref() else {
            return 0.0;
        };
        let count = doc.page_count();
        if count == 0 {
            return 0.0;
        }
        if self.is_flow() {
            let Some(st) = self.flow_state.as_ref() else {
                return 0.0;
            };
            if st.layout.columns > 1 {
                let rows = st.layout.rows.max(1);
                if rows <= 1 {
                    return 0.0;
                }
                let row = st.row.min(rows - 1);
                return (row as f32 / (rows - 1) as f32).clamp(0.0, 1.0);
            }
            let total = st.layout.total_words;
            if total <= 1 {
                return 0.0;
            }
            let _ = bounds;
            let word = st.cursor.as_ref().map(|c| c.pos.word).unwrap_or(0);
            (word as f32 / (total - 1) as f32).clamp(0.0, 1.0)
        } else if !self.is_multi() && self.is_scroll() {
            let total = self.scroll_total();
            let max = (total - bounds.height()).max(0.0);
            if max <= 0.01 {
                0.0
            } else {
                (self.scroll_y.clamp(0.0, max) / max).clamp(0.0, 1.0)
            }
        } else if count <= 1 {
            0.0
        } else {
            (self.page.min(count - 1) as f32 / (count - 1) as f32).clamp(0.0, 1.0)
        }
    }

    fn overlay_hit(&self, view: egui::Rect, pos: egui::Pos2) -> OverlayHit {
        if self.doc.is_none() {
            return OverlayHit::None;
        }
        if self.settings.show_scrubber {
            let progress = self.scrubber_progress;
            if self.scrubber.hits_thumb(view, progress, pos) {
                return OverlayHit::Scrubber;
            }
        }
        let (left, right) = controls::nav_button_rects(view);
        // The visible pills are generous, and the clickable zone extends a
        // little beyond them so an easy click near the arrow always turns the
        // page. The right zone expands inward/up/down only, staying clear of
        // the scrubber thumb at the extreme right edge.
        let prev_hit = left.expand2(egui::vec2(18.0, 24.0));
        let next_hit = egui::Rect::from_min_max(
            egui::pos2(right.min.x - 18.0, right.min.y - 24.0),
            egui::pos2(right.max.x + 4.0, right.max.y + 24.0),
        );
        if prev_hit.contains(pos) {
            return OverlayHit::Prev;
        }
        if next_hit.contains(pos) {
            return OverlayHit::Next;
        }
        OverlayHit::None
    }

    /// Edge page-turner pills appear as soon as the pointer approaches either
    /// side of the page. The generous reveal zone reaches 190 pt horizontally
    /// and 240 pt vertically beyond each pill, so the buttons are easy to find
    /// without cluttering the middle of the reading surface.
    fn nav_proximity(button: egui::Rect, pointer: Option<egui::Pos2>) -> bool {
        pointer.is_some_and(|p| button.expand2(egui::vec2(190.0, 240.0)).contains(p))
    }

    fn pointer_suppressed(&self, view: egui::Rect, press_origin: Option<egui::Pos2>) -> bool {
        self.scrubber.is_dragging()
            || press_origin.is_some_and(|p| self.overlay_hit(view, p) != OverlayHit::None)
    }

    /// True only for a primary double-click on the reading surface itself.
    ///
    /// The edge turners and the scrubber are painted inside the viewer's own
    /// `Response`, so egui reports double-clicks on those buttons on that same
    /// response. `press_origin` is already cleared on the release frame where
    /// `double_clicked()` becomes true, so the click position itself must also
    /// be on the surface, never on one of the painted overlay controls.
    fn viewer_double_clicked(
        &self,
        response: &egui::Response,
        view: egui::Rect,
        ctx: &egui::Context,
    ) -> bool {
        if !response.double_clicked() {
            return false;
        }
        let press_origin = ctx.input(|i| i.pointer.press_origin());
        if self.pointer_suppressed(view, press_origin) {
            return false;
        }
        let click_pos = response
            .interact_pointer_pos()
            .or_else(|| ctx.input(|i| i.pointer.interact_pos()));
        !click_pos.is_some_and(|pos| self.overlay_hit(view, pos) != OverlayHit::None)
    }

    fn set_overlay_cursor(&self, ctx: &egui::Context, hit: OverlayHit, fallback: egui::CursorIcon) {
        let icon = match hit {
            OverlayHit::Prev | OverlayHit::Next => egui::CursorIcon::PointingHand,
            OverlayHit::Scrubber => {
                if self.scrubber.is_dragging() {
                    egui::CursorIcon::Grabbing
                } else {
                    egui::CursorIcon::Grab
                }
            }
            OverlayHit::None => fallback,
        };
        ctx.set_cursor_icon(icon);
    }

    fn handle_overlay_click(&mut self, view: egui::Rect, pos: egui::Pos2) {
        match self.overlay_hit(view, pos) {
            OverlayHit::Prev => {
                self.clear_selection();
                self.turn(-1);
            }
            OverlayHit::Next => {
                self.clear_selection();
                self.turn(1);
            }
            OverlayHit::None | OverlayHit::Scrubber => {}
        }
    }

    // -- text selection, panning gesture and highlighter actions -----------

    /// Clear the mouse selection and any right-click highlight target.
    fn clear_selection(&mut self) {
        self.selection = None;
        self.context_highlight = None;
    }

    /// True when a fresh primary drag should move the page instead of
    /// selecting text. Ctrl/Command pans temporarily; image-only documents pan
    /// by default because they have no text to select.
    fn drag_defaults_to_pan(&self, ctx: &egui::Context) -> bool {
        self.pan_mode
            || ctx.input(|i| i.modifiers.ctrl || i.modifiers.command)
            || !self
                .doc
                .as_ref()
                .is_some_and(|d| d.supports_text_selection())
    }

    /// True when the pointer is close enough to a selectable word to show the
    /// text I-beam cursor. Only called in Select mode (never over Pan/Ctrl).
    fn pointer_over_text(&mut self, view: egui::Rect, pos: egui::Pos2, ppp: f32) -> bool {
        let Some(doc) = self.doc.clone() else {
            return false;
        };
        if !doc.supports_text_selection() {
            return false;
        }
        let Some(pane) = self.pane_for_screen_point(view, pos, ppp) else {
            return false;
        };
        match doc.kind {
            crate::book::Kind::Pdf => {
                if pane.page & FLOW_PAGE_BIT as usize != 0 {
                    return false;
                }
                let (pw, ph) = doc.page_size(pane.page);
                let words = self.pdf_words_for_page(pane.page);
                pdf_word_near(&words, &pane, pw, ph, pos).is_some_and(|(_, d2)| d2 <= 7.0 * 7.0)
            }
            crate::book::Kind::Epub => {
                let boxes = doc.epub_text_boxes(pane.page);
                let (cw, ch) = doc.page_size(pane.page);
                epub_word_near(&boxes, &pane, cw, ch, pos).is_some_and(|(_, d2)| d2 <= 7.0 * 7.0)
            }
            _ => false,
        }
    }

    fn pdf_words_for_page(&mut self, page: usize) -> Arc<Vec<crate::pdf::PdfWord>> {
        if let Some((cached_page, words)) = &self.pdf_words_cache {
            if *cached_page == page {
                return words.clone();
            }
        }
        let words = Arc::new(
            self.doc
                .as_ref()
                .map(|d| d.pdf_words(page))
                .unwrap_or_default(),
        );
        self.pdf_words_cache = Some((page, words.clone()));
        words
    }

    /// Screen geometry of the page/pane under a reader-surface point.
    fn pane_for_screen_point(
        &self,
        view: egui::Rect,
        pos: egui::Pos2,
        ppp: f32,
    ) -> Option<PagePane> {
        let doc = self.doc.as_ref()?;
        if !view.contains(pos) {
            return None;
        }
        if self.is_flow() {
            return self
                .flow_visible_panes(view, ppp)
                .into_iter()
                .find(|p| p.screen.contains(pos));
        }
        if self.is_multi() {
            let grid = self.last_grid.as_ref()?;
            let idx = grid.cells.iter().position(|c| c.contains(pos))?;
            let page = grid.batch_start + idx;
            if page >= doc.page_count() {
                return None;
            }
            let (pw, ph) = doc.page_size(page);
            let zoom = self.pane_effective_zoom(idx);
            let cell = grid.cells[idx];
            let center = if self.pane_center[idx] == egui::Vec2::ZERO {
                egui::vec2(pw * 0.5, ph * 0.5)
            } else {
                self.pane_center[idx]
            };
            let min = egui::pos2(
                cell.center().x - center.x * zoom,
                cell.center().y - center.y * zoom,
            );
            return Some(PagePane {
                page,
                screen: egui::Rect::from_min_size(min, egui::vec2(pw * zoom, ph * zoom)),
                clip: cell,
                zoom,
                selected: page == self.page,
            });
        }
        if self.is_scroll() {
            let (page, screen) = self
                .visible_pages(view, ppp)
                .into_iter()
                .find(|(_, r)| r.contains(pos))?;
            return Some(PagePane {
                page,
                screen,
                clip: view,
                zoom: self.zoom,
                selected: false,
            });
        }
        let screen = self.page_screen_rect(view, ppp);
        screen.contains(pos).then_some(PagePane {
            page: self.page,
            screen,
            clip: view,
            zoom: self.zoom,
            selected: false,
        })
    }

    /// All painted page/column panes currently visible, in screen order. Used
    /// to extend an EPUB selection smoothly across Flow columns, Flow rows,
    /// adjacent Scroll pages and multi-page grid cells.
    fn visible_reader_panes(&self, view: egui::Rect, ppp: f32) -> Vec<PagePane> {
        let Some(doc) = self.doc.as_ref() else {
            return Vec::new();
        };
        if self.is_flow() {
            return self.flow_visible_panes(view, ppp);
        }
        if self.is_multi() {
            let Some(grid) = self.last_grid.as_ref() else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for idx in 0..grid.cells.len().min(8) {
                let page = grid.batch_start + idx;
                if page >= doc.page_count() {
                    break;
                }
                let (pw, ph) = doc.page_size(page);
                let zoom = self.pane_effective_zoom(idx);
                let cell = grid.cells[idx];
                let center = if self.pane_center[idx] == egui::Vec2::ZERO {
                    egui::vec2(pw * 0.5, ph * 0.5)
                } else {
                    self.pane_center[idx]
                };
                let screen = egui::Rect::from_min_size(
                    egui::pos2(
                        cell.center().x - center.x * zoom,
                        cell.center().y - center.y * zoom,
                    ),
                    egui::vec2(pw * zoom, ph * zoom),
                );
                out.push(PagePane {
                    page,
                    screen,
                    clip: cell,
                    zoom,
                    selected: page == self.page,
                });
            }
            return out;
        }
        if self.is_scroll() {
            return self
                .visible_pages(view, ppp)
                .into_iter()
                .map(|(page, screen)| PagePane {
                    page,
                    screen,
                    clip: view,
                    zoom: self.zoom,
                    selected: false,
                })
                .collect();
        }
        vec![PagePane {
            page: self.page,
            screen: self.page_screen_rect(view, ppp),
            clip: view,
            zoom: self.zoom,
            selected: false,
        }]
    }

    /// Canonical EPUB word under (or nearest to) a drag pointer. The pane under
    /// the pointer is searched first; in gutters/outside the page the nearest
    /// visible word across all panes wins, so dragging across a column, row,
    /// grid cell or page boundary extends the selection with a canonical range.
    fn epub_focus_for_pointer(
        &self,
        doc: &Document,
        view: egui::Rect,
        pos: egui::Pos2,
        ppp: f32,
    ) -> Option<u32> {
        if let Some(pane) = self.pane_for_screen_point(view, pos, ppp) {
            let boxes = doc.epub_text_boxes(pane.page);
            let (cw, ch) = doc.page_size(pane.page);
            if let Some((canon, _)) = epub_word_near(&boxes, &pane, cw, ch, pos) {
                return Some(canon);
            }
        }
        let mut best: Option<(u32, f32)> = None;
        for pane in self.visible_reader_panes(view, ppp) {
            if pane.screen.width() <= 0.0 || pane.screen.height() <= 0.0 {
                continue;
            }
            let boxes = doc.epub_text_boxes(pane.page);
            let (cw, ch) = doc.page_size(pane.page);
            if let Some((canon, d2)) = epub_word_near(&boxes, &pane, cw, ch, pos) {
                if best.map_or(true, |(_, bd)| d2 < bd) {
                    best = Some((canon, d2));
                }
            }
        }
        best.map(|(canon, _)| canon)
    }

    fn make_pdf_selection(
        words: &[crate::pdf::PdfWord],
        pane: &PagePane,
        pw: f32,
        ph: f32,
        anchor_word: usize,
        focus_word: usize,
    ) -> Option<Selection> {
        if words.is_empty() || anchor_word >= words.len() || focus_word >= words.len() {
            return None;
        }
        let start_word = anchor_word.min(focus_word);
        let end_word = anchor_word.max(focus_word);
        let text = pdf_selection_text(words, start_word, end_word);
        let rects = pdf_selection_rects(words, start_word, end_word, pw, ph);
        (!text.is_empty() && !rects.is_empty()).then_some(Selection::Pdf(PdfSelection {
            page: pane.page,
            start_word,
            end_word,
            text,
            rects,
        }))
    }

    fn begin_text_selection(
        &mut self,
        view: egui::Rect,
        pos: egui::Pos2,
        ppp: f32,
    ) -> Option<SelectionDrag> {
        let doc = self.doc.clone()?;
        let pane = self.pane_for_screen_point(view, pos, ppp)?;
        match doc.kind {
            crate::book::Kind::Pdf => {
                let words = self.pdf_words_for_page(pane.page);
                if words.is_empty() {
                    return None;
                }
                let (pw, ph) = doc.page_size(pane.page);
                let (anchor_word, d2) = pdf_word_near(&words, &pane, pw, ph, pos)?;
                // Begin only when the press is on or very near actual text.
                if d2 > 9.0 * 9.0 {
                    return None;
                }
                self.selection =
                    Self::make_pdf_selection(&words, &pane, pw, ph, anchor_word, anchor_word);
                Some(SelectionDrag::Pdf {
                    page: pane.page,
                    anchor_word,
                    pane,
                })
            }
            crate::book::Kind::Epub => {
                let boxes = doc.epub_text_boxes(pane.page);
                let (cw, ch) = doc.page_size(pane.page);
                let (anchor_word, d2) = epub_word_near(&boxes, &pane, cw, ch, pos)?;
                if d2 > 9.0 * 9.0 {
                    return None;
                }
                let text = doc.epub_copy_text(anchor_word, anchor_word);
                if text.is_empty() {
                    return None;
                }
                self.selection = Some(Selection::Epub(EpubSelection {
                    start_word: anchor_word,
                    end_word: anchor_word,
                    text,
                }));
                Some(SelectionDrag::Epub { anchor_word })
            }
            _ => None,
        }
    }

    /// Begin one primary drag: either panning or selecting, fixed for the
    /// lifetime of the gesture.
    fn begin_drag_gesture(
        &mut self,
        ctx: &egui::Context,
        view: egui::Rect,
        pos: egui::Pos2,
        ppp: f32,
    ) {
        self.selection_drag = None;
        self.drag_pan = false;
        self.multi_drag_pane = None;
        self.context_highlight = None;
        if self.drag_defaults_to_pan(ctx) {
            self.drag_pan = true;
            self.clear_selection();
            return;
        }
        if let Some(drag) = self.begin_text_selection(view, pos, ppp) {
            self.selection_drag = Some(drag);
            self.update_selection_drag(ctx, pos);
        }
    }

    fn update_selection_drag(&mut self, ctx: &egui::Context, pos: egui::Pos2) {
        let Some(drag) = self.selection_drag.clone() else {
            return;
        };
        match drag {
            SelectionDrag::Pdf {
                page,
                anchor_word,
                pane,
            } => {
                let Some(doc) = self.doc.as_ref() else { return };
                if doc.kind != crate::book::Kind::Pdf || page >= doc.page_count() {
                    return;
                }
                let (pw, ph) = doc.page_size(page);
                let words = self.pdf_words_for_page(page);
                let Some((focus_word, _)) = pdf_word_near(&words, &pane, pw, ph, pos) else {
                    return;
                };
                if let Some(sel) =
                    Self::make_pdf_selection(&words, &pane, pw, ph, anchor_word, focus_word)
                {
                    if self.selection.as_ref() != Some(&sel) {
                        self.selection = Some(sel);
                        ctx.request_repaint();
                    }
                }
            }
            SelectionDrag::Epub { anchor_word } => {
                let Some(doc) = self.doc.clone() else { return };
                if doc.kind != crate::book::Kind::Epub {
                    return;
                }
                // Resolve the live pane under the pointer on every move so a
                // drag can begin in one Flow column / grid cell / Scroll page
                // and finish in another. The stored anchor is canonical, so
                // the result is one logical range across all panes in between.
                let view = self.view_rect;
                let ppp = ctx.pixels_per_point().max(0.1);
                let Some(focus_word) = self.epub_focus_for_pointer(&doc, view, pos, ppp) else {
                    return;
                };
                let start_word = anchor_word.min(focus_word);
                let end_word = anchor_word.max(focus_word);
                let text = doc.epub_copy_text(start_word, end_word);
                if text.is_empty() {
                    return;
                }
                let sel = Selection::Epub(EpubSelection {
                    start_word,
                    end_word,
                    text,
                });
                if self.selection.as_ref() != Some(&sel) {
                    self.selection = Some(sel);
                    ctx.request_repaint();
                }
            }
        }
    }

    fn end_drag_gesture(&mut self) {
        self.selection_drag = None;
        self.drag_pan = false;
        self.multi_drag_pane = None;
    }

    /// Copy the active selection on explicit user request (Ctrl+C or the
    /// context menu). Nothing else in the reader touches the clipboard.
    fn copy_selection(&mut self, ctx: &egui::Context) -> bool {
        let Some(text) = self.selection.as_ref().map(|s| s.text().to_owned()) else {
            return false;
        };
        if text.is_empty() {
            return false;
        }
        ctx.copy_text(text.clone());
        let chars = text.chars().count();
        self.notify(format!(
            "Copied {chars} character{}",
            if chars == 1 { "" } else { "s" }
        ));
        true
    }

    fn anchor_from_selection(&self) -> Option<HighlightAnchor> {
        match self.selection.as_ref()? {
            Selection::Pdf(sel) => Some(HighlightAnchor::Pdf {
                rects: sel
                    .rects
                    .iter()
                    .map(|r| PdfHighlightRect {
                        page: sel.page as u32,
                        x0: r[0],
                        y0: r[1],
                        x1: r[2],
                        y1: r[3],
                    })
                    .collect(),
            }),
            Selection::Epub(sel) => Some(HighlightAnchor::Epub(EpubHighlightRange {
                start_word: sel.start_word,
                start_offset: 0,
                end_word: sel.end_word.saturating_add(1),
                end_offset: 0,
            })),
        }
    }

    /// Highlight the current selection (or recolour an identical existing
    /// anchor) and persist immediately. Returns the anchor id, if valid.
    fn apply_highlight_color(&mut self, color: [u8; 3]) -> Option<u64> {
        let anchor = self.anchor_from_selection()?;
        let (id, changed) = self.annotations.add_highlight(&self.doc_key, anchor, color);
        if id == 0 {
            return None;
        }
        if changed {
            if let Err(e) = self.annotations.save() {
                self.notify(format!("Could not save highlight: {e}"));
            } else {
                self.notify(format!("Highlighted in {}", highlighter::hex_color(color)));
            }
        }
        self.highlighter.select(color);
        Some(id)
    }

    fn recolor_highlight(&mut self, id: u64, color: [u8; 3]) {
        if self.annotations.recolor_highlight(&self.doc_key, id, color) {
            if let Err(e) = self.annotations.save() {
                self.notify(format!("Could not save highlight colour: {e}"));
            } else {
                self.notify(format!(
                    "Highlight colour updated to {}",
                    highlighter::hex_color(color)
                ));
                self.highlighter.select(color);
            }
        }
    }

    fn remove_highlight(&mut self, id: u64) {
        if self.annotations.remove_highlight(&self.doc_key, id) {
            if let Err(e) = self.annotations.save() {
                self.notify(format!("Could not save highlight removal: {e}"));
            } else {
                self.notify("Highlight removed");
            }
            if self.context_highlight == Some(id) {
                self.context_highlight = None;
            }
        }
    }

    /// Persistent highlight under a point on a painted pane, topmost first.
    fn user_highlight_at(&self, doc: &Document, pane: &PagePane, pos: egui::Pos2) -> Option<u64> {
        if pane.screen.width() <= 0.0 || pane.screen.height() <= 0.0 {
            return None;
        }
        let nx = (pos.x - pane.screen.min.x) / pane.screen.width();
        let ny = (pos.y - pane.screen.min.y) / pane.screen.height();
        if !(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny) {
            return None;
        }
        let (cw, ch) = doc.page_size(pane.page);
        let (px, py) = (nx * cw, ny * ch);
        for h in self.annotations.highlights(&self.doc_key).iter().rev() {
            match (&h.anchor, doc.kind) {
                (HighlightAnchor::Pdf { rects }, crate::book::Kind::Pdf) => {
                    if rects.iter().any(|r| {
                        r.page as usize == pane.page
                            && nx >= r.x0
                            && nx <= r.x1
                            && ny >= r.y0
                            && ny <= r.y1
                    }) {
                        return Some(h.id);
                    }
                }
                (HighlightAnchor::Epub(range), crate::book::Kind::Epub) => {
                    if doc
                        .epub_range_rects(pane.page, range)
                        .iter()
                        .any(|r| px >= r[0] && px <= r[2] && py >= r[1] && py <= r[3])
                    {
                        return Some(h.id);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Right-click menu for copying/highlighting a selection and for
    /// recolouring/removing an existing highlight under the pointer.
    fn selection_context_menu(
        &mut self,
        response: &egui::Response,
        ctx: &egui::Context,
        view: egui::Rect,
        ppp: f32,
    ) {
        if !response.secondary_clicked() {
            // Keep the target other frames; only refresh on a right-click.
        } else if let Some(pos) = response.interact_pointer_pos() {
            self.context_highlight = self
                .doc
                .clone()
                .zip(self.pane_for_screen_point(view, pos, ppp))
                .and_then(|(doc, pane)| self.user_highlight_at(&doc, &pane, pos));
        }
        let colors = self.active_colors();
        response.context_menu(|ui| {
            let has_selection = self
                .selection
                .as_ref()
                .is_some_and(|s| !s.text().is_empty());
            if has_selection {
                if ui
                    .add(egui::Button::new("Copy").shortcut_text("Ctrl+C"))
                    .clicked()
                {
                    self.copy_selection(ctx);
                    ui.close_menu();
                }
            }
            if let Some(id) = self.context_highlight {
                ui.label(
                    egui::RichText::new("Recolour this highlight")
                        .small()
                        .color(ThemeColors::egui_color(colors.muted)),
                );
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    for rgb in self.highlighter.colors() {
                        let (rect, r) =
                            ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::click());
                        ui.painter()
                            .rect_filled(rect, 6.0, ThemeColors::egui_color(rgb));
                        let stroke = if r.hovered() {
                            egui::Stroke::new(2.0_f32, ThemeColors::egui_color(colors.accent))
                        } else {
                            egui::Stroke::new(1.0_f32, ThemeColors::with_alpha(colors.muted, 120))
                        };
                        ui.painter()
                            .rect_stroke(rect, 6.0, stroke, egui::StrokeKind::Inside);
                        if r.on_hover_text(format!("Recolour {}", highlighter::hex_color(rgb)))
                            .clicked()
                        {
                            self.recolor_highlight(id, rgb);
                            ui.close_menu();
                        }
                    }
                });
                if ui.button("Remove highlight").clicked() {
                    self.remove_highlight(id);
                    ui.close_menu();
                }
            } else if has_selection {
                ui.label(
                    egui::RichText::new("Highlight selection")
                        .small()
                        .color(ThemeColors::egui_color(colors.muted)),
                );
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    for rgb in self.highlighter.colors() {
                        let (rect, r) =
                            ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::click());
                        let fill = ThemeColors::egui_color(rgb);
                        ui.painter().rect_filled(rect, 6.0, fill);
                        let stroke = if r.hovered() {
                            egui::Stroke::new(2.0_f32, ThemeColors::egui_color(colors.accent))
                        } else {
                            egui::Stroke::new(1.0_f32, ThemeColors::with_alpha(colors.muted, 120))
                        };
                        ui.painter()
                            .rect_stroke(rect, 6.0, stroke, egui::StrokeKind::Inside);
                        if r.on_hover_text(highlighter::hex_color(rgb)).clicked() {
                            self.apply_highlight_color(rgb);
                            ui.close_menu();
                        }
                    }
                });
                if ui.button("More colours…").clicked() {
                    self.show_highlighter = true;
                    ui.close_menu();
                }
            }
            if !has_selection && self.context_highlight.is_none() {
                ui.add_enabled(false, egui::Button::new("Drag over text to select"));
                ui.label(
                    egui::RichText::new("Then copy or highlight it here.")
                        .small()
                        .color(ThemeColors::egui_color(colors.muted)),
                );
            }
        });
    }

    // -- input ---------------------------------------------------------------

    fn single_input(&mut self, response: &egui::Response, view: egui::Rect, ctx: &egui::Context) {
        let hovered = response.hovered();
        let pointer = ctx.input(|i| i.pointer.hover_pos()).filter(|_| hovered);
        let press_origin = ctx.input(|i| i.pointer.press_origin());
        let suppress = self.pointer_suppressed(view, press_origin);
        let hit_hover = pointer
            .map(|p| self.overlay_hit(view, p))
            .unwrap_or(OverlayHit::None);
        let hovers_overlay = hit_hover != OverlayHit::None;
        let mut wheel = 0.0f32;
        let mut pinch = 1.0f32;
        if hovered && !hovers_overlay {
            ctx.input(|i| {
                wheel = i.raw_scroll_delta.y;
                pinch = i.zoom_delta();
            });
        }
        if self.selection_drag.is_none() && (wheel.abs() > 0.01 || (pinch - 1.0).abs() > 0.001) {
            let old = self.zoom;
            let mut target = self.zoom;
            if wheel.abs() > 0.01 {
                target *= (wheel * 0.0022).exp();
            }
            if (pinch - 1.0).abs() > 0.001 {
                target *= pinch;
            }
            self.set_zoom(target, pointer, view);
            if (self.zoom - old).abs() > 1e-7 {
                self.slot.note_interaction(ctx);
            }
        }
        let ppp = ctx.pixels_per_point().max(0.1);
        if response.drag_started() && !suppress {
            if let Some(pos) = press_origin.or(pointer) {
                self.begin_drag_gesture(ctx, view, pos, ppp);
            }
        }
        if response.dragged() && !suppress {
            if self.selection_drag.is_some() {
                if let Some(pos) = response.interact_pointer_pos() {
                    self.update_selection_drag(ctx, pos);
                }
            } else if self.drag_pan {
                let delta = response.drag_delta();
                if delta.length_sq() > 0.0 {
                    self.center -= egui::vec2(delta.x, delta.y) / self.zoom.max(1e-5);
                    self.fit = Fit::Free;
                }
            }
        }
        if response.drag_stopped() {
            self.end_drag_gesture();
        }
        if self.viewer_double_clicked(response, view, ctx) {
            self.reset_zoom(view, ctx);
        } else if response.clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                if self.overlay_hit(view, pos) == OverlayHit::None {
                    self.clear_selection();
                }
                self.handle_overlay_click(view, pos);
            }
        }
        self.clamp_pan(view);
        let selecting = self.selection_drag.is_some();
        let pan_drag = self.drag_pan && response.dragged() && !suppress;
        let fallback = if pan_drag {
            egui::CursorIcon::Grabbing
        } else if selecting {
            egui::CursorIcon::Text
        } else if !self.drag_defaults_to_pan(ctx)
            && pointer.is_some_and(|p| self.pointer_over_text(view, p, ppp))
        {
            egui::CursorIcon::Text
        } else if self.drag_defaults_to_pan(ctx) {
            egui::CursorIcon::Grab
        } else {
            egui::CursorIcon::Default
        };
        if let Some(pos) = pointer {
            self.set_overlay_cursor(ctx, self.overlay_hit(view, pos), fallback);
        } else if self.scrubber.is_dragging() {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        }
    }

    fn scroll_input(&mut self, response: &egui::Response, view: egui::Rect, ctx: &egui::Context) {
        let hovered = response.hovered();
        let pointer = ctx.input(|i| i.pointer.hover_pos()).filter(|_| hovered);
        let press_origin = ctx.input(|i| i.pointer.press_origin());
        let suppress = self.pointer_suppressed(view, press_origin);
        let hit_hover = pointer
            .map(|p| self.overlay_hit(view, p))
            .unwrap_or(OverlayHit::None);
        let hovers_overlay = hit_hover != OverlayHit::None;
        let mut wheel = 0.0f32;
        let mut pinch = 1.0f32;
        if hovered && !hovers_overlay {
            ctx.input(|i| {
                wheel = i.raw_scroll_delta.y;
                pinch = i.zoom_delta();
            });
        }
        if self.selection_drag.is_none() && (pinch - 1.0).abs() > 0.001 {
            if self.scroll_zoom(pinch, pointer, view) {
                self.slot.note_interaction(ctx);
            }
        } else if self.selection_drag.is_none() && wheel.abs() > 0.01 {
            let speed = self.settings.scroll_speed.clamp(0.25, 5.0);
            self.scroll_y -= wheel * speed;
            self.clear_selection();
        }
        let ppp = ctx.pixels_per_point().max(0.1);
        if response.drag_started() && !suppress {
            if let Some(pos) = press_origin.or(pointer) {
                self.begin_drag_gesture(ctx, view, pos, ppp);
            }
        }
        if response.dragged() && !suppress {
            if self.selection_drag.is_some() {
                if let Some(pos) = response.interact_pointer_pos() {
                    self.update_selection_drag(ctx, pos);
                }
            } else if self.drag_pan {
                let delta = response.drag_delta();
                if delta.length_sq() > 0.0 {
                    self.scroll_y -= delta.y;
                    self.center.x += delta.x / self.zoom.max(1e-5);
                }
            }
        }
        if response.drag_stopped() {
            self.end_drag_gesture();
        }
        if self.viewer_double_clicked(response, view, ctx) {
            // Reset the view size (fit width) while keeping the page point
            // under the cursor exactly where it is. This must never jump to
            // the start of the book.
            self.set_fit(Fit::Width, view, pointer, ctx);
        } else if response.clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                if self.overlay_hit(view, pos) == OverlayHit::None {
                    self.clear_selection();
                }
                self.handle_overlay_click(view, pos);
            }
        }
        self.clamp_scroll(view);
        if self.refresh_current_page(view) {
            self.record_progress();
        }
        let selecting = self.selection_drag.is_some();
        let pan_drag = self.drag_pan && response.dragged() && !suppress;
        let fallback = if hit_hover == OverlayHit::None && pan_drag {
            egui::CursorIcon::Grabbing
        } else if hit_hover == OverlayHit::None && selecting {
            egui::CursorIcon::Text
        } else if hit_hover == OverlayHit::None
            && !self.drag_pan
            && !self.drag_defaults_to_pan(ctx)
            && pointer.is_some_and(|p| self.pointer_over_text(view, p, ppp))
        {
            egui::CursorIcon::Text
        } else {
            egui::CursorIcon::Default
        };
        if let Some(pos) = pointer {
            self.set_overlay_cursor(ctx, self.overlay_hit(view, pos), fallback);
        } else if self.scrubber.is_dragging() {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        }
    }

    fn grid_layout(&self, view: egui::Rect) -> Option<GridLayout> {
        let doc = self.doc.as_ref()?;
        let batch_start = self.batch_start(self.page);
        let n = self.batch_len(batch_start);
        if n == 0 {
            return None;
        }
        let inner = egui::Rect::from_min_max(
            egui::pos2(view.min.x + 42.0, view.min.y + 10.0),
            egui::pos2(view.max.x - 42.0, view.max.y - 10.0),
        );
        if inner.width() <= 60.0 || inner.height() <= 60.0 {
            return None;
        }
        let gap = 10.0f32;
        let mut best_cols = 1usize;
        let mut best_score = -1.0f32;
        let sides: Vec<(f32, f32)> = (0..n).map(|i| doc.page_size(batch_start + i)).collect();
        for cols in 1..=n {
            let rows = n.div_ceil(cols);
            let cw = (inner.width() - (cols - 1) as f32 * gap) / cols as f32;
            let ch = (inner.height() - (rows - 1) as f32 * gap) / rows as f32;
            if cw <= 2.0 || ch <= 2.0 {
                continue;
            }
            let mut score = 0.0f32;
            for &(pw, ph) in &sides {
                let s = ((cw - 10.0) / pw.max(1.0))
                    .min((ch - 10.0) / ph.max(1.0))
                    .max(0.0);
                score += (pw * s) * (ph * s);
            }
            if score > best_score + 0.5 {
                best_score = score;
                best_cols = cols;
            }
        }
        let cols = best_cols;
        let rows = n.div_ceil(cols);
        let cw = (inner.width() - (cols - 1) as f32 * gap) / cols as f32;
        let ch = (inner.height() - (rows - 1) as f32 * gap) / rows as f32;
        let mut cells = Vec::with_capacity(n);
        let mut base = Vec::with_capacity(n);
        for row in 0..rows {
            let row_items = if row == rows - 1 {
                n - (rows - 1) * cols
            } else {
                cols
            };
            let row_width = row_items as f32 * cw + (row_items.saturating_sub(1)) as f32 * gap;
            let row_left = inner.center().x - row_width * 0.5;
            for col in 0..row_items {
                let i = row * cols + col;
                let x = row_left + col as f32 * (cw + gap);
                let y = inner.min.y + row as f32 * (ch + gap);
                cells.push(egui::Rect::from_min_size(
                    egui::pos2(x, y),
                    egui::vec2(cw, ch),
                ));
                let (pw, ph) = sides[i];
                let s = ((cw - 10.0) / pw.max(1.0))
                    .min((ch - 10.0) / ph.max(1.0))
                    .max(MIN_ZOOM);
                base.push(s);
            }
        }
        let _ = cols;
        Some(GridLayout {
            batch_start,
            cells,
            base,
        })
    }

    fn pane_at(&self, grid: &GridLayout, pos: egui::Pos2) -> Option<usize> {
        grid.cells.iter().position(|c| c.contains(pos))
    }

    fn multi_input(
        &mut self,
        response: &egui::Response,
        view: egui::Rect,
        ctx: &egui::Context,
        grid: &GridLayout,
    ) {
        let hovered = response.hovered();
        let pointer = ctx.input(|i| i.pointer.hover_pos());
        let press_origin = ctx.input(|i| i.pointer.press_origin());
        let suppress = self.pointer_suppressed(view, press_origin);
        let hit_hover = pointer
            .map(|p| self.overlay_hit(view, p))
            .unwrap_or(OverlayHit::None);
        let over_overlay = hit_hover != OverlayHit::None;
        let hover_pane = pointer
            .filter(|_| hovered && !over_overlay)
            .and_then(|p| self.pane_at(grid, p));
        let mut wheel = 0.0f32;
        let mut pinch = 1.0f32;
        if hovered && !over_overlay && hover_pane.is_some() {
            ctx.input(|i| {
                wheel = i.raw_scroll_delta.y;
                pinch = i.zoom_delta();
            });
        }
        if let Some(idx) = hover_pane.filter(|_| self.selection_drag.is_none()) {
            let mut factor = 1.0f32;
            if wheel.abs() > 0.01 {
                factor *= (wheel * 0.0022).exp();
            }
            if (pinch - 1.0).abs() > 0.001 {
                factor *= pinch;
            }
            if (factor - 1.0).abs() > 1e-5 {
                self.zoom_pane_by(idx, factor, pointer, ctx);
            }
        }
        let ppp = ctx.pixels_per_point().max(0.1);
        if response.drag_started() && !suppress {
            let start = press_origin
                .or(pointer)
                .filter(|p| grid.cells.iter().any(|c| c.contains(*p)));
            if let Some(pos) = start {
                self.begin_drag_gesture(ctx, view, pos, ppp);
                let touched = if self.drag_pan {
                    press_origin
                        .or(pointer)
                        .and_then(|p| self.pane_at(grid, p))
                        .or(hover_pane)
                } else {
                    match &self.selection_drag {
                        Some(SelectionDrag::Pdf { page, .. })
                            if (*page >= grid.batch_start
                                && *page < grid.batch_start + grid.cells.len()) =>
                        {
                            Some(*page - grid.batch_start)
                        }
                        _ => None,
                    }
                };
                if let Some(idx) = touched {
                    if self.drag_pan {
                        self.multi_drag_pane = Some(idx);
                    }
                    if self.page != grid.batch_start + idx {
                        self.page = grid.batch_start + idx;
                        self.record_progress();
                    }
                }
            }
        }
        if response.dragged() && !suppress {
            if self.selection_drag.is_some() {
                if let Some(pos) = response.interact_pointer_pos() {
                    self.update_selection_drag(ctx, pos);
                }
            } else if self.drag_pan {
                let delta = response.drag_delta();
                if delta.length_sq() > 0.0 {
                    let idx = self
                        .multi_drag_pane
                        .or(hover_pane)
                        .unwrap_or_else(|| self.active_pane());
                    if idx < grid.cells.len() {
                        let scale = self.pane_effective_zoom(idx).max(1e-5);
                        self.pane_center[idx] -= egui::vec2(delta.x, delta.y) / scale;
                        self.clamp_pane_pan(idx, grid.cells[idx]);
                        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                    }
                }
            }
        }
        if response.drag_stopped() {
            self.end_drag_gesture();
        }
        if self.viewer_double_clicked(response, view, ctx) {
            if let Some(idx) = pointer.and_then(|p| self.pane_at(grid, p)).or(hover_pane) {
                self.reset_pane_fit(idx, ctx);
            }
        } else if response.clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                self.clear_selection();
                match self.overlay_hit(view, pos) {
                    OverlayHit::Prev => self.turn(-1),
                    OverlayHit::Next => self.turn(1),
                    OverlayHit::None if !suppress => {
                        if let Some(idx) = self.pane_at(grid, pos) {
                            let page = grid.batch_start + idx;
                            if page < self.doc.as_ref().map(|d| d.page_count()).unwrap_or(0)
                                && page != self.page
                            {
                                self.page = page;
                                self.record_progress();
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let pan_drag = self.drag_pan && response.dragged() && !suppress;
        let fallback = match pointer {
            Some(p) if hovered && !over_overlay && self.pane_at(grid, p).is_some() => {
                if pan_drag {
                    egui::CursorIcon::Grabbing
                } else if self.selection_drag.is_some() {
                    egui::CursorIcon::Text
                } else if !self.drag_defaults_to_pan(ctx) && self.pointer_over_text(view, p, ppp) {
                    egui::CursorIcon::Text
                } else if self.drag_pan || self.drag_defaults_to_pan(ctx) {
                    egui::CursorIcon::Grab
                } else {
                    egui::CursorIcon::Default
                }
            }
            _ => egui::CursorIcon::Default,
        };
        if let Some(pos) = pointer {
            self.set_overlay_cursor(ctx, self.overlay_hit(view, pos), fallback);
        } else if self.scrubber.is_dragging() {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        }
    }
}

// ---------------------------------------------------------------------------
// Viewer: drawing, tile layers, highlights, markers and overlays
// ---------------------------------------------------------------------------

impl Ketab {
    /// Dim the complete application window, chrome included. This is a raw
    /// paint-only layer above tooltips/popups: it never intercepts pointer or
    /// keyboard input, so navigation, title-bar controls and settings keep
    /// working normally while dimmed.
    fn paint_window_dimmer(&self, ctx: &egui::Context) {
        let dim = self.settings.dim_alpha();
        if dim <= 0.001 {
            return;
        }
        let alpha = (dim.clamp(0.0, 0.75) * 255.0).round() as u8;
        if alpha == 0 {
            return;
        }
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::new("ketab-window-dimmer"),
        ));
        painter.rect_filled(
            ctx.screen_rect(),
            0.0,
            egui::Color32::from_black_alpha(alpha),
        );
    }

    fn draw_viewer(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let previous_view = self.view_rect;
        let available = ui.available_rect_before_wrap();
        let (view, response) =
            ui.allocate_exact_size(available.size(), egui::Sense::click_and_drag());
        self.view_rect = view;
        let colors = self.active_colors();
        let style = self.settings.render_style();
        let painter = ui.painter_at(view);
        // Flow mode has no page cards: the whole viewer background IS the page.
        let viewer_bg = if self.is_flow() && self.doc.is_some() {
            ThemeColors::egui_color(style.paper)
        } else {
            ThemeColors::egui_color(colors.app_bg)
        };
        painter.rect_filled(view, 0.0, viewer_bg);
        let ppp = ctx.pixels_per_point().max(0.1);

        if self.doc.is_none() {
            let text = if let Some(err) = &self.error {
                format!("Could not open the file\n\n{err}")
            } else {
                "Open a PDF, CBZ, EPUB or image\n\nDrag a file here, press O, or use Open above.\nMouse wheel zooms; use the Library button to build an optional catalog.".to_string()
            };
            painter.text(
                view.center(),
                egui::Align2::CENTER_CENTER,
                text,
                egui::FontId::proportional(18.0),
                ThemeColors::egui_color(colors.muted),
            );
            return;
        }
        if view.width() < 8.0 || view.height() < 8.0 {
            return;
        }
        // Toolbar capsules may request a measuring pass; only trust the final
        // pass's viewport when aligning a newly opened PDF.
        if self.pdf_open_at_top && !ctx.will_discard() {
            if self.fit == Fit::Free
                && self
                    .doc
                    .as_ref()
                    .is_some_and(|d| d.kind == crate::book::Kind::Pdf)
            {
                if self.pdf_open_top_view == Some(view.size()) {
                    // Second stable pass: the window has finished opening and
                    // any automatic first-frame resize has landed. Stop moving.
                    self.pdf_open_at_top = false;
                    self.pdf_open_top_view = None;
                } else {
                    self.pdf_open_top_view = Some(view.size());
                    let (pw, ph) = self.page_size();
                    let z = self.zoom.max(1e-5);
                    // A page smaller than the viewport stays centred; a larger
                    // page starts at its top-left with a small, zoom-compensated
                    // margin so the title and first lines are visible at 100%
                    // (and at any restored percentage) without changing it.
                    self.center = Self::pdf_home_center(view, pw, ph, z);
                    self.clamp_pan(view);
                }
            } else {
                self.pdf_open_at_top = false;
                self.pdf_open_top_view = None;
            }
        }

        let had_view = self.view_size.x > 0.0 && self.view_size.y > 0.0;
        let resized = (view.width() - self.view_size.x).abs() > 0.5
            || (view.height() - self.view_size.y).abs() > 0.5;
        if resized {
            self.view_size = egui::vec2(view.width(), view.height());
        }
        if !self.is_multi() && !self.is_flow() && self.fit != Fit::Free {
            if self.is_scroll() {
                if !had_view {
                    // First real layout for this view mode.
                    self.apply_fit(view);
                } else if resized {
                    if self.scroll_refit_for_view_change(previous_view, view) {
                        self.slot.note_interaction(ctx);
                    }
                }
            } else if resized {
                self.apply_fit(view);
            }
        }
        if self.is_scroll() {
            if let Some(p) = self.pending_scroll_page.take() {
                self.scroll_to_page(p);
                self.clamp_scroll(view);
            }
        }
        if self.is_flow() {
            self.flow_update(view, ctx, Instant::now());
        }

        // Thumb geometry from the state drawn last frame is used for overlay
        // hit testing before this frame's input is processed.
        self.scrubber_progress = self.view_progress(view);
        let grid = if self.is_multi() {
            self.grid_layout(view)
        } else {
            None
        };
        if let Some(g) = &grid {
            self.last_grid = Some(g.clone());
        } else if self.is_multi() {
            self.last_grid = None;
        }
        if self.is_multi() {
            let start = self.batch_start(self.page);
            let len = self.batch_len(start);
            if len == 0 || self.page < start || self.page >= start + len {
                self.page = start;
            }
        }

        if self.is_flow() {
            self.flow_input(&response, view, ctx);
        } else if let Some(g) = &grid {
            self.multi_input(&response, view, ctx, g);
        } else if self.is_scroll() {
            self.scroll_input(&response, view, ctx);
        } else {
            self.single_input(&response, view, ctx);
        }

        let Some(doc) = self.doc.clone() else { return };
        self.selection_context_menu(&response, ctx, view, ppp);
        let now = Instant::now();
        self.poll_tiles(ctx);

        // Build the panes and settle the tile scale for each zoomable view.
        let mut draw_panes: Vec<(PagePane, u32, bool)> = Vec::new();
        if self.is_flow() {
            let desired = tiles::quantize((self.zoom.max(1e-5) * ppp).max(1e-4));
            let (q, allow, switched) = self.slot.settle(desired, now, ctx);
            if switched {
                self.pool.clear_pending();
            }
            for pane in self.flow_visible_panes(view, ppp) {
                draw_panes.push((pane, q, allow));
            }
        } else if let Some(g) = &grid {
            let batch_len = g.cells.len();
            for idx in 0..batch_len.min(8) {
                let page = g.batch_start + idx;
                if page >= doc.page_count() {
                    break;
                }
                let (pw, ph) = doc.page_size(page);
                let base = g.base.get(idx).copied().unwrap_or(0.25).max(MIN_ZOOM);
                let max_mult = self.pane_max_mult(base);
                self.pane_zoom[idx] = self.pane_zoom[idx].clamp(1.0, max_mult);
                if self.pane_center[idx] == egui::Vec2::ZERO {
                    self.pane_center[idx] = egui::vec2(pw * 0.5, ph * 0.5);
                }
                let zoom = base * self.pane_zoom[idx];
                let cell = g.cells[idx];
                let min = self.snap(
                    egui::pos2(
                        cell.center().x - self.pane_center[idx].x * zoom,
                        cell.center().y - self.pane_center[idx].y * zoom,
                    ),
                    ppp,
                );
                let screen = egui::Rect::from_min_size(min, egui::vec2(pw * zoom, ph * zoom));
                let desired = tiles::quantize((zoom * ppp).max(1e-4));
                let (q, allow, _) = self.pane_slots[idx].settle(desired, now, ctx);
                draw_panes.push((
                    PagePane {
                        page,
                        screen,
                        clip: cell,
                        zoom,
                        selected: page == self.page,
                    },
                    q,
                    allow,
                ));
            }
        } else {
            let desired = tiles::quantize((self.zoom * ppp).max(1e-4));
            let (q, allow, switched) = self.slot.settle(desired, now, ctx);
            if switched {
                self.pool.clear_pending();
            }
            if self.is_scroll() {
                for (i, rect) in self.visible_pages(view, ppp) {
                    draw_panes.push((
                        PagePane {
                            page: i,
                            screen: rect,
                            clip: view,
                            zoom: self.zoom,
                            selected: false,
                        },
                        q,
                        allow,
                    ));
                }
            } else {
                draw_panes.push((
                    PagePane {
                        page: self.page,
                        screen: self.page_screen_rect(view, ppp),
                        clip: view,
                        zoom: self.zoom,
                        selected: false,
                    },
                    q,
                    allow,
                ));
            }
        }

        let is_virtual = |page: usize| page & FLOW_PAGE_BIT as usize != 0;
        for (pane, _, _) in &draw_panes {
            if !is_virtual(pane.page) {
                self.paint_page_backdrop(&painter, pane, style);
            }
        }
        for (pane, q, allow) in &draw_panes {
            self.paint_page_content(&painter, &doc, pane, *q, *allow, style, ppp);
            self.paint_user_highlights(&painter, &doc, pane, &colors);
            if !is_virtual(pane.page) {
                self.paint_search_highlights(&painter, pane);
            }
            self.paint_selection(&painter, &doc, pane);
        }

        for (pane, _, _) in &draw_panes {
            if !is_virtual(pane.page) {
                self.paint_page_markers(&painter, pane, &colors);
            }
        }
        if self.is_multi() {
            let pointer = ctx.input(|i| i.pointer.hover_pos());
            let hovered = pointer.and_then(|p| {
                draw_panes
                    .iter()
                    .find(|(pane, _, _)| pane.clip.contains(p))
                    .map(|(pane, _, _)| pane.page)
            });
            self.paint_grid_chrome(&painter, &draw_panes, &colors, hovered);
        }

        // Edge buttons for previous/next page (or batch in the grid). They are
        // deliberately invisible until the pointer approaches or enters their
        // side of the viewer, keeping the reading surface uncluttered.
        let (left_nav, right_nav) = controls::nav_button_rects(view);
        let pointer_now = ctx.input(|i| i.pointer.hover_pos());
        let hover_hit = pointer_now
            .map(|p| self.overlay_hit(view, p))
            .unwrap_or(OverlayHit::None);
        let near = |rect: egui::Rect| Self::nav_proximity(rect, pointer_now);
        if hover_hit == OverlayHit::Prev || near(left_nav) {
            controls::paint_nav_button(
                &painter,
                left_nav,
                false,
                hover_hit == OverlayHit::Prev,
                self.can_turn(-1),
                &colors,
            );
        }
        if hover_hit == OverlayHit::Next || near(right_nav) {
            controls::paint_nav_button(
                &painter,
                right_nav,
                true,
                hover_hit == OverlayHit::Next,
                self.can_turn(1),
                &colors,
            );
        }

        // Page scrubber (optional, top-bar toggle).
        self.scrubber_progress = self.view_progress(view);
        if self.settings.show_scrubber {
            let count = doc.page_count();
            let bubble = if self.is_flow() {
                match self.flow_current_row().filter(|_| {
                    self.flow_state
                        .as_ref()
                        .is_some_and(|st| st.layout.columns > 1)
                }) {
                    Some((row, rows, _)) => format!(
                        "View {} / {}  ·  source page {}",
                        row + 1,
                        rows,
                        self.page.min(count.saturating_sub(1)) + 1
                    ),
                    None => format!(
                        "{}%  ·  page {}",
                        (self.scrubber_progress * 100.0).round(),
                        self.page.min(count.saturating_sub(1)) + 1
                    ),
                }
            } else {
                format!(
                    "Page {} / {}",
                    self.page.min(count.saturating_sub(1)) + 1,
                    count.max(1)
                )
            };
            let output = self
                .scrubber
                .show(ui, view, self.scrubber_progress, &bubble, &colors);
            if output.changed {
                self.apply_scrubber_progress(output.value, view, ctx);
                self.scrubber_progress = self.view_progress(view);
            }
        }

        // Bound GPU texture memory with a least-recently-used eviction.
        if self.tiles.len() > self.tile_limit {
            let mut keys: Vec<(TileKey, u64)> =
                self.tiles.iter().map(|(k, v)| (*k, v.used)).collect();
            keys.sort_unstable_by_key(|(_, used)| *used);
            let drop_n = self.tiles.len().saturating_sub(self.tile_keep);
            for (key, _) in keys.into_iter().take(drop_n) {
                self.tiles.remove(&key);
            }
        }
    }

    fn poll_tiles(&mut self, ctx: &egui::Context) {
        for done in self.pool.poll() {
            if done.key.epoch != self.epoch {
                continue;
            }
            if let Some(canvas) = done.canvas {
                if canvas.w == 0 || canvas.h == 0 {
                    continue;
                }
                let img = egui::ColorImage {
                    size: [canvas.w, canvas.h],
                    pixels: canvas.as_color32(),
                };
                let tex = ctx.load_texture("ketab-tile", img, egui::TextureOptions::LINEAR);
                self.tick += 1;
                let entry = TileEntry {
                    tex,
                    used: self.tick,
                };
                self.tiles.insert(done.key, entry);
            }
        }
    }

    fn paint_page_backdrop(&self, painter: &egui::Painter, pane: &PagePane, style: RenderStyle) {
        let visible = pane.screen.intersect(pane.clip);
        if visible.width() <= 0.0 || visible.height() <= 0.0 {
            return;
        }
        let p = painter.with_clip_rect(pane.clip);
        let shadow = pane.screen.translate(egui::vec2(0.0, 3.0)).expand(2.0);
        p.rect_filled(shadow, 3.0, egui::Color32::from_black_alpha(110));
        p.rect_filled(pane.screen, 1.0, ThemeColors::egui_color(style.paper));
    }

    fn visible_layer_tiles(
        &self,
        doc: &Arc<Document>,
        pane: &PagePane,
        q: u32,
        collect_missing: bool,
    ) -> Vec<LayerTile> {
        let (pw, ph) = doc.page_size(pane.page);
        let zoom = pane.zoom.max(1e-5);
        let dev = tiles::scale_of(q.max(1));
        let tile = tiles::TILE_PX as f32;
        let page_w = (pw * dev).round().max(1.0);
        let page_h = (ph * dev).round().max(1.0);
        let clip = pane.screen.intersect(pane.clip);
        if clip.width() <= 0.0 || clip.height() <= 0.0 {
            return Vec::new();
        }
        let vx0 = ((clip.min.x - pane.screen.min.x) / zoom).clamp(0.0, pw);
        let vx1 = ((clip.max.x - pane.screen.min.x) / zoom).clamp(0.0, pw);
        let vy0 = ((clip.min.y - pane.screen.min.y) / zoom).clamp(0.0, ph);
        let vy1 = ((clip.max.y - pane.screen.min.y) / zoom).clamp(0.0, ph);
        if vx1 <= vx0 || vy1 <= vy0 {
            return Vec::new();
        }
        let max_tx = ((page_w / tile).ceil() as i64).clamp(1, u16::MAX as i64);
        let max_ty = ((page_h / tile).ceil() as i64).clamp(1, u16::MAX as i64);
        let tx0 = ((vx0 * dev) / tile).floor() as i64;
        let tx1 = (((vx1 * dev) - 0.01) / tile).floor() as i64;
        let ty0 = ((vy0 * dev) / tile).floor() as i64;
        let ty1 = (((vy1 * dev) - 0.01) / tile).floor() as i64;
        let tx0 = tx0.clamp(0, max_tx - 1);
        let tx1 = tx1.clamp(tx0, max_tx - 1);
        let ty0 = ty0.clamp(0, max_ty - 1);
        let ty1 = ty1.clamp(ty0, max_ty - 1);
        let mut out = Vec::with_capacity(((tx1 - tx0 + 1) * (ty1 - ty0 + 1)).max(0) as usize);
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let x0 = tx as f32 * tile;
                let y0 = ty as f32 * tile;
                let x1 = (x0 + tile).min(page_w);
                let y1 = (y0 + tile).min(page_h);
                let key = TileKey {
                    epoch: self.epoch,
                    page: pane.page as u32,
                    scale_q: q,
                    tx: tx as u16,
                    ty: ty as u16,
                };
                let screen = egui::Rect::from_min_max(
                    egui::pos2(
                        pane.screen.min.x + (x0 / dev) * zoom,
                        pane.screen.min.y + (y0 / dev) * zoom,
                    ),
                    egui::pos2(
                        pane.screen.min.x + (x1 / dev) * zoom,
                        pane.screen.min.y + (y1 / dev) * zoom,
                    ),
                );
                let missing = if collect_missing && !self.tiles.contains_key(&key) {
                    Some(raster::Rect::new(x0 / dev, y0 / dev, x1 / dev, y1 / dev))
                } else {
                    None
                };
                out.push(LayerTile {
                    key,
                    screen,
                    missing,
                });
            }
        }
        out
    }

    fn paint_layer_cached(
        &mut self,
        painter: &egui::Painter,
        pane: &PagePane,
        tiles: &[LayerTile],
    ) {
        for t in tiles {
            if let Some(entry) = self.tiles.get_mut(&t.key) {
                self.tick += 1;
                entry.used = self.tick;
                if let Some((screen, uv)) = crop_to_view(t.screen, pane.clip, full_uv()) {
                    painter.image(entry.tex.id(), screen, uv, egui::Color32::WHITE);
                }
            }
        }
    }

    fn paint_page_content(
        &mut self,
        painter: &egui::Painter,
        doc: &Arc<Document>,
        pane: &PagePane,
        q_layer: u32,
        allow_requests: bool,
        style: RenderStyle,
        _ppp: f32,
    ) {
        let mut target_tiles = self.visible_layer_tiles(doc, pane, q_layer, allow_requests);
        if target_tiles.is_empty() {
            return;
        }
        let missing_any = target_tiles.iter().any(|t| t.missing.is_some());
        if missing_any {
            // Keep showing the closest cached scales underneath while sharper
            // tiles render. They are stretched to the live zoom, so continuous
            // zooming never blanks or fades.
            let mut scales: Vec<u32> = self
                .tiles
                .keys()
                .filter(|k| {
                    k.epoch == self.epoch && k.page == pane.page as u32 && k.scale_q != q_layer
                })
                .map(|k| k.scale_q)
                .collect();
            scales.sort_unstable();
            scales.dedup();
            let target_scale = tiles::scale_of(q_layer).max(1e-5);
            scales.sort_by(|a, b| {
                let da = (tiles::scale_of(*a) / target_scale).log2().abs();
                let db = (tiles::scale_of(*b) / target_scale).log2().abs();
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            });
            scales.truncate(2);
            for fb_q in scales.into_iter().rev() {
                let fb_tiles = self.visible_layer_tiles(doc, pane, fb_q, false);
                self.paint_layer_cached(painter, pane, &fb_tiles);
            }
        }
        if allow_requests {
            let center = pane.clip.center();
            let mut requests: Vec<(f32, TileKey, raster::Rect)> = target_tiles
                .iter()
                .filter_map(|t| {
                    t.missing.map(|rect| {
                        let d = t.screen.center() - center;
                        (d.x * d.x + d.y * d.y, t.key, rect)
                    })
                })
                .collect();
            if !requests.is_empty() {
                // The pool serves the front of its queue first; enqueue the
                // tiles nearest the viewport centre first for visible progress.
                requests.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
                for (_, key, rect) in requests {
                    self.pool.request(doc, key, rect, false, style);
                }
            }
            // Missing markers are already handled; cached tiles are painted below.
            for t in &mut target_tiles {
                t.missing = None;
            }
        }
        self.paint_layer_cached(painter, pane, &target_tiles);
    }

    fn paint_search_highlights(&self, painter: &egui::Painter, pane: &PagePane) {
        if self.search_hits.is_empty() {
            return;
        }
        let (pw, ph) = self.page_size_of(pane.page);
        if pw <= 0.0 || ph <= 0.0 {
            return;
        }
        let sx = pane.screen.width() / pw;
        let sy = pane.screen.height() / ph;
        let p = painter.with_clip_rect(pane.clip);
        for (idx, hit) in self.search_hits.iter().enumerate() {
            if hit.page != pane.page {
                continue;
            }
            let current = idx == self.search_index;
            let color = if current {
                egui::Color32::from_rgba_unmultiplied(255, 194, 48, 150)
            } else {
                egui::Color32::from_rgba_unmultiplied(255, 220, 110, 68)
            };
            for r in &hit.rects {
                let rect = egui::Rect::from_min_max(
                    egui::pos2(pane.screen.min.x + r[0] * sx, pane.screen.min.y + r[1] * sy),
                    egui::pos2(pane.screen.min.x + r[2] * sx, pane.screen.min.y + r[3] * sy),
                );
                if rect.width() <= 0.0 || rect.height() <= 0.0 {
                    continue;
                }
                p.rect_filled(rect, 2.0, color);
                if current {
                    p.rect_stroke(
                        rect,
                        2.0,
                        egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(214, 129, 20)),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }
    }

    /// Paint persistent user highlights above the page tiles and below search
    /// hits/selection, on every visible pane including Flow columns.
    fn paint_user_highlights(
        &self,
        painter: &egui::Painter,
        doc: &Document,
        pane: &PagePane,
        colors: &ThemeColors,
    ) {
        let highlights = self.annotations.highlights(&self.doc_key);
        if highlights.is_empty() || pane.screen.width() <= 0.0 || pane.screen.height() <= 0.0 {
            return;
        }
        let p = painter.with_clip_rect(pane.clip);
        let size = pane.screen.size();
        for h in highlights {
            let wash = highlighter::wash_color(h.color, colors);
            let rim = ThemeColors::with_alpha(h.color, 90);
            // Paint one local rectangle (normalized for PDF, page/column units
            // for EPUB) as a rounded translucent wash with a faint rim.
            let paint = |rect: egui::Rect| {
                if rect.width() > 0.2 && rect.height() > 0.2 {
                    p.rect_filled(rect, 2.0, wash);
                    p.rect_stroke(
                        rect,
                        2.0,
                        egui::Stroke::new(1.0_f32, rim),
                        egui::StrokeKind::Inside,
                    );
                }
            };
            match (&h.anchor, doc.kind) {
                (HighlightAnchor::Pdf { rects }, crate::book::Kind::Pdf) => {
                    for r in rects {
                        if r.page as usize != pane.page {
                            continue;
                        }
                        paint(egui::Rect::from_min_max(
                            pane.screen.min + egui::vec2(r.x0 * size.x, r.y0 * size.y),
                            pane.screen.min + egui::vec2(r.x1 * size.x, r.y1 * size.y),
                        ));
                    }
                }
                (HighlightAnchor::Epub(range), crate::book::Kind::Epub) => {
                    let (cw, ch) = doc.page_size(pane.page);
                    if cw > 0.0 && ch > 0.0 {
                        for r in doc.epub_range_rects(pane.page, range) {
                            paint(egui::Rect::from_min_max(
                                pane.screen.min
                                    + egui::vec2(r[0] / cw * size.x, r[1] / ch * size.y),
                                pane.screen.min
                                    + egui::vec2(r[2] / cw * size.x, r[3] / ch * size.y),
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Paint the active mouse selection on its page/column in every mode.
    fn paint_selection(&self, painter: &egui::Painter, doc: &Document, pane: &PagePane) {
        let colors = self.active_colors();
        let fill = highlighter::selection_color(&colors);
        let edge = ThemeColors::with_alpha(colors.accent, 160);
        let p = painter.with_clip_rect(pane.clip);
        let size = pane.screen.size();
        let paint_rect = |rect: egui::Rect| {
            if rect.width() > 0.2 && rect.height() > 0.2 {
                p.rect_filled(rect, 2.0, fill);
                p.rect_stroke(
                    rect,
                    2.0,
                    egui::Stroke::new(1.0_f32, edge),
                    egui::StrokeKind::Inside,
                );
            }
        };
        match self.selection.as_ref() {
            Some(Selection::Pdf(sel))
                if doc.kind == crate::book::Kind::Pdf
                    && sel.page == pane.page
                    && pane.page & FLOW_PAGE_BIT as usize == 0 =>
            {
                for r in &sel.rects {
                    paint_rect(egui::Rect::from_min_max(
                        pane.screen.min + egui::vec2(r[0] * size.x, r[1] * size.y),
                        pane.screen.min + egui::vec2(r[2] * size.x, r[3] * size.y),
                    ));
                }
            }
            Some(Selection::Epub(sel)) if doc.kind == crate::book::Kind::Epub => {
                let range = EpubHighlightRange {
                    start_word: sel.start_word,
                    start_offset: 0,
                    end_word: sel.end_word.saturating_add(1),
                    end_offset: 0,
                };
                let (cw, ch) = doc.page_size(pane.page);
                if cw > 0.0 && ch > 0.0 {
                    for r in doc.epub_range_rects(pane.page, &range) {
                        paint_rect(egui::Rect::from_min_max(
                            pane.screen.min + egui::vec2(r[0] / cw * size.x, r[1] / ch * size.y),
                            pane.screen.min + egui::vec2(r[2] / cw * size.x, r[3] / ch * size.y),
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    fn paint_page_markers(&self, painter: &egui::Painter, pane: &PagePane, colors: &ThemeColors) {
        let Some(doc) = self.annotations.doc(&self.doc_key) else {
            return;
        };
        let bookmarked = doc.bookmarks.contains(&pane.page);
        let has_note = doc
            .notes
            .get(&pane.page)
            .is_some_and(|n| !n.trim().is_empty());
        if !bookmarked && !has_note {
            return;
        }
        let area = pane.screen.intersect(pane.clip);
        if area.width() < 14.0 || area.height() < 20.0 {
            return;
        }
        let p = painter.with_clip_rect(pane.clip);
        let right = area.max.x - 10.0;
        let top = area.min.y + 10.0;
        let mut x = right - 16.0;
        if bookmarked {
            let pts = vec![
                egui::pos2(x, top),
                egui::pos2(x + 16.0, top),
                egui::pos2(x + 16.0, top + 27.0),
                egui::pos2(x + 8.0, top + 21.0),
                egui::pos2(x, top + 27.0),
            ];
            p.add(egui::Shape::convex_polygon(
                pts,
                ThemeColors::egui_color(colors.accent),
                egui::Stroke::new(1.0_f32, egui::Color32::from_black_alpha(40)),
            ));
            x -= 22.0;
        }
        if has_note {
            let rect = egui::Rect::from_min_size(egui::pos2(x, top), egui::vec2(17.0, 17.0));
            p.rect_filled(rect, 4.0, ThemeColors::egui_color(colors.card));
            p.rect_stroke(
                rect,
                4.0,
                egui::Stroke::new(1.0_f32, ThemeColors::egui_color(colors.accent)),
                egui::StrokeKind::Inside,
            );
            let ink = ThemeColors::egui_color(colors.text);
            for k in 0..3 {
                let y = rect.min.y + 5.0 + k as f32 * 3.2;
                p.line_segment(
                    [
                        egui::pos2(rect.min.x + 4.0, y),
                        egui::pos2(rect.max.x - 4.0, y),
                    ],
                    egui::Stroke::new(1.0_f32, ink),
                );
            }
        }
    }

    fn paint_grid_chrome(
        &self,
        painter: &egui::Painter,
        panes: &[(PagePane, u32, bool)],
        colors: &ThemeColors,
        hovered_page: Option<usize>,
    ) {
        let border = ThemeColors::with_alpha(colors.muted, 70);
        let accent = ThemeColors::egui_color(colors.accent);
        for (pane, _, _) in panes {
            let cell = pane.clip;
            let hovered = hovered_page == Some(pane.page);
            let stroke = if pane.selected {
                egui::Stroke::new(2.0_f32, accent)
            } else if hovered {
                egui::Stroke::new(1.5_f32, ThemeColors::with_alpha(colors.accent, 170))
            } else {
                egui::Stroke::new(1.0_f32, border)
            };
            painter.rect_stroke(cell.shrink(2.0), 6.0, stroke, egui::StrokeKind::Inside);
            let label = format!("Page {}  ·  {:.0}%", pane.page + 1, pane.zoom * 100.0);
            let galley = painter.layout_no_wrap(
                label,
                egui::FontId::proportional(11.0),
                ThemeColors::egui_color(colors.text),
            );
            let badge = egui::Rect::from_min_size(
                egui::pos2(cell.min.x + 8.0, cell.max.y - 8.0 - galley.size().y - 6.0),
                egui::vec2(galley.size().x + 14.0, galley.size().y + 6.0),
            );
            painter.rect_filled(badge, 5.0, ThemeColors::with_alpha(colors.card, 225));
            painter.rect_stroke(
                badge,
                5.0,
                egui::Stroke::new(1.0_f32, border),
                egui::StrokeKind::Inside,
            );
            painter.galley(
                egui::pos2(badge.min.x + 7.0, badge.min.y + 3.0),
                galley,
                ThemeColors::egui_color(colors.text),
            );
        }
    }

    fn apply_scrubber_progress(&mut self, value: f32, view: egui::Rect, ctx: &egui::Context) {
        let Some(doc) = self.doc.as_ref() else { return };
        let count = doc.page_count();
        if count == 0 {
            return;
        }
        self.clear_selection();
        let v = value.clamp(0.0, 1.0);
        if self.is_flow() {
            let view_rect = self.view_rect;
            let info = self
                .flow_state
                .as_ref()
                .map(|st| (st.layout.clone(), st.layout.rows.max(1)));
            if let Some((layout, rows)) = info {
                if layout.columns > 1 {
                    let target = (v * rows.saturating_sub(1) as f32).round() as usize;
                    if self.flow_goto_row(target.min(rows - 1), view_rect) {
                        ctx.request_repaint();
                    }
                    return;
                }
                let total = layout.total_words;
                if total > 0 {
                    let word = ((total - 1) as f32 * v).round() as u32;
                    if let Some(pos) = layout.locate_word(word) {
                        if let Some(token) = layout.token_at(pos.column, pos.y) {
                            self.flow_place_cursor(view_rect, token, pos, None);
                        }
                    }
                }
            }
        } else if self.is_multi() {
            let target = ((count - 1) as f32 * v).round() as usize;
            let old_batch = self.batch_start(self.page);
            self.page = target.min(count - 1);
            if self.batch_start(self.page) != old_batch {
                self.reset_panes_for_current_batch();
            }
            self.record_progress();
        } else if self.is_scroll() {
            let total = self.scroll_total();
            let max = (total - view.height()).max(0.0);
            self.scroll_y = v * max;
            self.clamp_scroll(view);
            if self.refresh_current_page(view) {
                self.record_progress();
            }
        } else {
            let target = ((count - 1) as f32 * v).round() as usize;
            let target = target.min(count - 1);
            if target != self.page {
                self.page = target;
                let (pw, ph) = self.page_size_of(target);
                self.center = egui::vec2(pw * 0.5, ph * 0.5);
                self.record_progress();
            }
        }
        ctx.request_repaint();
    }
}

#[cfg(test)]
/// Page-space rectangle covered by a tile, clipped to the page edges.
fn page_tile_rect(q: u32, tx: u16, ty: u16, pw: f32, ph: f32) -> Option<egui::Rect> {
    let ts = tiles::tile_units(q);
    let x0 = (tx as f32 * ts).min(pw);
    let y0 = (ty as f32 * ts).min(ph);
    let x1 = ((tx as f32 + 1.0) * ts).min(pw);
    let y1 = ((ty as f32 + 1.0) * ts).min(ph);
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    Some(egui::Rect::from_min_max(
        egui::pos2(x0, y0),
        egui::pos2(x1, y1),
    ))
}

fn full_uv() -> egui::Rect {
    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0))
}

/// Crop a textured rectangle to the visible part of the window. The UVs are
/// cropped by the same fraction as the screen rectangle.
fn crop_to_view(
    screen: egui::Rect,
    view: egui::Rect,
    uv: egui::Rect,
) -> Option<(egui::Rect, egui::Rect)> {
    if screen.width() <= 0.0 || screen.height() <= 0.0 {
        return None;
    }
    let visible = screen.intersect(view);
    if visible.width() <= 0.0 || visible.height() <= 0.0 {
        return None;
    }
    let fx0 = (visible.min.x - screen.min.x) / screen.width();
    let fx1 = (visible.max.x - screen.min.x) / screen.width();
    let fy0 = (visible.min.y - screen.min.y) / screen.height();
    let fy1 = (visible.max.y - screen.min.y) / screen.height();
    let uv = egui::Rect::from_min_max(
        egui::pos2(uv.min.x + fx0 * uv.width(), uv.min.y + fy0 * uv.height()),
        egui::pos2(uv.min.x + fx1 * uv.width(), uv.min.y + fy1 * uv.height()),
    );
    Some((visible, uv))
}

// ---------------------------------------------------------------------------
// Chrome: toolbar, search bar, status bar, browser, help, library onboarding
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchAct {
    None,
    Fresh,
    Next,
    Prev,
    Close,
}

impl Ketab {
    fn top_bar(&mut self, ctx: &egui::Context) {
        let colors = self.active_colors();
        let now = Instant::now();
        let has_doc = self.doc.is_some();
        let in_reader = self.mode == AppMode::Reader;
        let can_search = self.doc.as_ref().is_some_and(|d| d.supports_search());
        let can_flow = self.doc.as_ref().is_some_and(|d| d.supports_flow());
        let doc_pages = self.doc.as_ref().map(|d| d.page_count()).unwrap_or(0);
        let fullscreen = Self::is_fullscreen(ctx);
        egui::TopBottomPanel::top("ketab-top")
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(ThemeColors::egui_color(colors.chrome)).inner_margin(egui::Margin::symmetric(10, 7)))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                // Row 1: brand and primary document controls on the left; the
                // compact utility cluster stays pinned to the top-right.
                ui.horizontal_top(|ui| {
                    let total_w = ui.available_width();
                    let wide = total_w >= 1040.0;
                    let right_w = if wide { 384.0 } else { 196.0 };
                    let left_w = (total_w - right_w - 8.0).max(220.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(left_w, 0.0),
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            ui.set_width(left_w);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                                ui_kit::group(ui, &colors, |ui| {
                                    if ui_kit::button(ui, "Open", Some(Icon::Open), false, true, &colors)
                                        .on_hover_text("Open a file or folder (O)")
                                        .clicked()
                                    {
                                        self.show_browser = true;
                                        self.browser.needs_refresh = true;
                                    }
                                });
                                ui_kit::group(ui, &colors, |ui| {
                                    let can_prev = in_reader && self.can_turn(-1);
                                    if ui_kit::icon_button(ui, Icon::ChevronLeft, "Previous page or screen (Left arrow)", false, can_prev, &colors).clicked() {
                                        self.turn(-1);
                                    }
                                    if doc_pages > 0 {
                                        let mut page = self.page.min(doc_pages - 1) + 1;
                                        let resp = ui.add(egui::DragValue::new(&mut page).range(1..=doc_pages).speed(0.35));
                                        if resp.changed() && in_reader {
                                            self.goto(page as isize - 1);
                                        }
                                        ui.add(egui::Label::new(
                                            egui::RichText::new(format!("/ {doc_pages}")).color(ThemeColors::egui_color(colors.muted)).size(12.5),
                                        ));
                                    } else {
                                        ui.label(egui::RichText::new("- / -").color(ThemeColors::egui_color(colors.muted)));
                                    }
                                    let can_next = in_reader && self.can_turn(1);
                                    if ui_kit::icon_button(ui, Icon::ChevronRight, "Next page or screen (Right arrow)", false, can_next, &colors).clicked() {
                                        self.turn(1);
                                    }
                                });
                                ui_kit::group(ui, &colors, |ui| {
                                    let can_zoom = in_reader && has_doc;
                                    if ui_kit::icon_button(ui, Icon::Minus, "Zoom out (-)", false, can_zoom, &colors).clicked() {
                                        self.scale_zoom(1.0 / 1.25, self.view_rect, ctx);
                                    }
                                    // `controls::zoom_field` edits a zoom *factor* (0.01..=512) and renders it as a percentage.
                                    let mut zoom_value = if can_zoom { self.current_zoom_display() } else { 1.0 };
                                    let zoomed = controls::zoom_field(ui, &mut zoom_value) && can_zoom;
                                    if zoomed {
                                        self.apply_zoom_field(zoom_value, self.view_rect, ctx);
                                    }
                                    if ui_kit::icon_button(ui, Icon::Plus, "Zoom in (+)", false, can_zoom, &colors).clicked() {
                                        self.scale_zoom(1.25, self.view_rect, ctx);
                                    }
                                    if ui_kit::button(ui, "Reset", Some(Icon::Reset), false, can_zoom, &colors)
                                        .on_hover_text("Reset zoom (0 or R). Fits all panes in multi-page view.")
                                        .clicked()
                                    {
                                        self.reset_zoom(self.view_rect, ctx);
                                    }
                                    if ui_kit::button(ui, "100%", None, false, can_zoom, &colors)
                                        .on_hover_text("Zoom to 100% (1)")
                                        .clicked()
                                    {
                                        self.apply_zoom_field(1.0, self.view_rect, ctx);
                                    }
                                });
                            });
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        ui_kit::group(ui, &colors, |ui| {
                            if ui_kit::icon_button(ui, Icon::CollapseUp, "Collapse toolbar for a bigger reading view", false, in_reader, &colors).clicked() {
                                self.top_collapsed = true;
                                self.show_text_settings = false;
                                self.show_highlighter = false;
                                ctx.request_repaint();
                            }
                            if ui_kit::icon_button(ui, Icon::Help, "Keyboard shortcuts and help", self.show_help, true, &colors).clicked() {
                                self.show_help = !self.show_help;
                            }
                            let settings_label = if wide { "Settings" } else { "" };
                            if ui_kit::button(ui, settings_label, Some(Icon::Settings), self.show_settings, true, &colors)
                                .on_hover_text("Appearance, reading, typography, library and performance")
                                .clicked()
                            {
                                self.show_settings = !self.show_settings;
                            }
                            let text_label = if wide { "Text settings" } else { "" };
                            if ui_kit::button(ui, text_label, Some(Icon::TextSettings), self.show_text_settings, true, &colors)
                                .on_hover_text("Text settings: font, size and spacing")
                                .clicked()
                            {
                                self.show_text_settings = !self.show_text_settings;
                            }
                            let library_label = if wide { "Library" } else { "" };
                            if ui_kit::button(ui, library_label, Some(Icon::Library), self.mode == AppMode::Library, true, &colors)
                                .on_hover_text("Open the optional local library")
                                .clicked()
                            {
                                self.toggle_library_mode(ctx);
                            }
                        });
                    });
                });
                // Row 2: reading modes, fits, reader tools and document tabs.
                if in_reader && has_doc {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                        ui_kit::group(ui, &colors, |ui| {
                            let single_on = !self.is_multi() && !self.is_scroll() && !self.is_flow();
                            let scroll_on = self.is_scroll();
                            let flow_on = self.is_flow();
                            if ui_kit::button(ui, "Single", Some(Icon::Single), single_on, true, &colors)
                                .on_hover_text("One page at a time")
                                .clicked()
                            {
                                self.set_view_mode(false, ctx);
                            }
                            if ui_kit::button(ui, "Scroll", Some(Icon::Scroll), scroll_on, true, &colors)
                                .on_hover_text("Continuous column: wheel scrolls, Ctrl+wheel or pinch zooms")
                                .clicked()
                            {
                                self.set_view_mode(true, ctx);
                            }
                            let flow = ui_kit::button(ui, "Flow", Some(Icon::Flow), flow_on, can_flow, &colors)
                                .on_hover_text(if can_flow {
                                    "Whole-screen reading: the background is the page and the bottom dial creates parallel text columns"
                                } else {
                                    "Flow mode is available for reflowable EPUB books"
                                });
                            if flow.clicked() && !flow_on {
                                self.enter_flow(ctx);
                            }
                        });
                        ui_kit::group(ui, &colors, |ui| {
                            if ui_kit::button(ui, "Pan", Some(Icon::Pan), self.pan_mode, true, &colors)
                                .on_hover_text(
                                    "Pan mode (P): drag to move the page instead of selecting text. In Select mode hold Ctrl while dragging to pan.",
                                )
                                .clicked()
                            {
                                self.pan_mode = !self.pan_mode;
                                self.context_highlight = None;
                                self.notify(if self.pan_mode {
                                    "Pan mode: drag to move the page. Press P to return to Select mode."
                                } else {
                                    "Select mode: drag over text to select it. Hold Ctrl to pan."
                                });
                            }
                            let ink = highlighter::hex_color(self.highlighter.active());
                            if ui_kit::button(ui, "Highlighter", Some(Icon::Highlighter), self.show_highlighter, true, &colors)
                                .on_hover_text(format!(
                                    "Highlighter colours (H). Current ink {ink}. Drag over text, then pick a colour; right-click a highlight to recolour or remove it."
                                ))
                                .clicked()
                            {
                                self.show_highlighter = !self.show_highlighter;
                            }
                        });
                        ui_kit::group(ui, &colors, |ui| {
                            if ui_kit::button(ui, "Fit width", Some(Icon::FitWidth), false, true, &colors)
                                .on_hover_text(if self.is_flow() { "Return to the default Flow zoom (W)" } else { "Fit page width (W)" })
                                .clicked()
                            {
                                self.set_fit(Fit::Width, self.view_rect, None, ctx);
                            }
                            if ui_kit::button(ui, "Fit page", Some(Icon::FitPage), false, true, &colors)
                                .on_hover_text(if self.is_flow() { "Return to the default Flow zoom (F)" } else { "Fit whole page (F)" })
                                .clicked()
                            {
                                self.set_fit(Fit::Page, self.view_rect, None, ctx);
                            }
                        });
                        ui_kit::group(ui, &colors, |ui| {
                            if ui_kit::button(ui, "Search", Some(Icon::Search), self.show_search, can_search, &colors)
                                .on_hover_text(if can_search { "Find text in this document (Ctrl+F)" } else { "Text search is available for EPUB and PDF documents" })
                                .clicked()
                            {
                                self.toggle_search(ctx);
                            }
                            if ui_kit::button(ui, "Scrubber", Some(Icon::Scrubber), self.settings.show_scrubber, true, &colors)
                                .on_hover_text("Show or hide the accurate page scrubber. Drag its thumb only.")
                                .clicked()
                            {
                                self.settings.show_scrubber = !self.settings.show_scrubber;
                                self.mark_settings_changed(now);
                            }
                            if ui_kit::button(
                                ui,
                                if fullscreen { "Exit full" } else { "Fullscreen" },
                                Some(if fullscreen { Icon::ExitFullscreen } else { Icon::Fullscreen }),
                                fullscreen,
                                true,
                                &colors,
                            )
                            .on_hover_text("Turn fullscreen mode on or off (F11). Press Esc to leave fullscreen.")
                            .clicked()
                            {
                                self.toggle_fullscreen(ctx);
                            }
                        });
                        ui_kit::group(ui, &colors, |ui| {
                            for (tab, label, icon, hint) in [
                                (PanelTab::Contents, "Contents", Icon::Contents, "Table of contents (when available)"),
                                (PanelTab::Notes, "Notes", Icon::Notes, "Notes saved to each page"),
                                (PanelTab::Bookmarks, "Bookmarks", Icon::Bookmarks, "Bookmarked pages"),
                            ] {
                                let on = self.doc_panel.open && self.doc_panel.active == tab;
                                if ui_kit::button(ui, label, Some(icon), on, true, &colors).on_hover_text(hint).clicked() {
                                    self.toggle_panel(tab, ctx);
                                }
                            }
                        });
                    });
                }
            });
    }

    fn toggle_panel(&mut self, tab: PanelTab, ctx: &egui::Context) {
        if self.doc.is_none() {
            return;
        }
        let was_open = self.doc_panel.open;
        self.doc_panel.toggle_tab(tab);
        if was_open && !self.doc_panel.open {
            self.flush_notes();
        }
        ctx.request_repaint();
    }

    fn toggle_library_mode(&mut self, ctx: &egui::Context) {
        if self.mode == AppMode::Library {
            if self.doc.is_some() {
                self.mode = AppMode::Reader;
            }
        } else {
            if self.settings.library_enabled {
                self.ensure_library_loaded();
            }
            self.mode = AppMode::Library;
        }
        ctx.request_repaint();
    }

    fn is_fullscreen(ctx: &egui::Context) -> bool {
        ctx.input(|i| i.viewport().fullscreen.unwrap_or(false))
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        let target = !Self::is_fullscreen(ctx);
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(target));
        ctx.request_repaint();
    }

    fn search_bar(&mut self, ctx: &egui::Context) {
        if !self.show_search || self.mode != AppMode::Reader || self.doc.is_none() {
            return;
        }
        let colors = self.active_colors();
        let mut act = SearchAct::None;
        egui::TopBottomPanel::top("ketab-search")
            .show_separator_line(false)
            .frame(
                egui::Frame::NONE
                    .fill(ThemeColors::egui_color(colors.chrome))
                    .inner_margin(egui::Margin::symmetric(10, 5)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Find in document")
                            .color(ThemeColors::egui_color(colors.muted))
                            .small(),
                    );
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .hint_text("Search text...")
                            .desired_width(240.0),
                    );
                    if self.search_focus {
                        resp.request_focus();
                        self.search_focus = false;
                    }
                    if resp.changed() {
                        self.search_hits.clear();
                        self.search_for.clear();
                        self.search_index = 0;
                    }
                    // A single-line TextEdit surrenders focus on Enter, so
                    // accept the key on either side of that transition.
                    let enter_key = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let enter = enter_key && (resp.has_focus() || resp.lost_focus());
                    let shift = ui.input(|i| i.modifiers.shift);
                    if enter {
                        let q = self.search_query.trim();
                        act = if q.is_empty() {
                            SearchAct::None
                        } else if self.search_for == q && !self.search_hits.is_empty() {
                            if shift {
                                SearchAct::Prev
                            } else {
                                SearchAct::Next
                            }
                        } else {
                            SearchAct::Fresh
                        };
                    }
                    if ui
                        .button("Find")
                        .on_hover_text("Find all occurrences (Enter)")
                        .clicked()
                    {
                        act = SearchAct::Fresh;
                    }
                    if ui
                        .button("Next")
                        .on_hover_text("Jump to the next match (Enter / F3)")
                        .clicked()
                    {
                        act = SearchAct::Next;
                    }
                    if ui
                        .button("Previous")
                        .on_hover_text("Jump to the previous match (Shift+Enter / Shift+F3)")
                        .clicked()
                    {
                        act = SearchAct::Prev;
                    }
                    if ui
                        .button("Close")
                        .on_hover_text("Close search (Esc)")
                        .clicked()
                    {
                        act = SearchAct::Close;
                    }
                    if !self.search_for.is_empty() {
                        if self.search_hits.is_empty() {
                            ui.label(
                                egui::RichText::new("No matches")
                                    .color(ThemeColors::egui_color(colors.muted)),
                            );
                        } else {
                            ui.label(format!(
                                "{} of {}",
                                self.search_index.min(self.search_hits.len() - 1) + 1,
                                self.search_hits.len()
                            ));
                        }
                    } else {
                        ui.label(
                            egui::RichText::new("Type a word or phrase, then press Enter")
                                .color(ThemeColors::egui_color(colors.muted))
                                .small(),
                        );
                    }
                });
            });
        match act {
            SearchAct::Fresh => {
                if self.run_search(ctx) && !self.search_hits.is_empty() {
                    self.jump_to_current_hit(ctx);
                }
            }
            SearchAct::Next => self.step_search(1, ctx),
            SearchAct::Prev => self.step_search(-1, ctx),
            SearchAct::Close => self.close_search(ctx),
            SearchAct::None => {}
        }
    }

    fn open_search(&mut self, ctx: &egui::Context) {
        let Some(doc) = self.doc.as_ref() else { return };
        if !doc.supports_search() {
            self.notify("Text search is available for EPUB and PDF documents.");
            return;
        }
        self.show_search = true;
        self.search_focus = true;
        ctx.request_repaint();
    }

    fn toggle_search(&mut self, ctx: &egui::Context) {
        if self.show_search {
            self.close_search(ctx);
        } else {
            self.open_search(ctx);
        }
    }

    fn close_search(&mut self, ctx: &egui::Context) {
        self.show_search = false;
        self.search_focus = false;
        self.search_hits.clear();
        self.search_for.clear();
        self.search_index = 0;
        ctx.memory_mut(|m| m.stop_text_input());
        ctx.request_repaint();
    }

    fn run_search(&mut self, ctx: &egui::Context) -> bool {
        let q = self.search_query.trim().to_string();
        self.search_hits.clear();
        self.search_for.clear();
        self.search_index = 0;
        if q.is_empty() {
            return false;
        }
        let Some(doc) = self.doc.clone() else {
            return false;
        };
        if !doc.supports_search() {
            self.notify("Text search is available for EPUB and PDF documents.");
            return false;
        }
        let hits = doc.search(&q);
        self.search_for = q;
        if hits.is_empty() {
            self.search_hits.clear();
            ctx.request_repaint();
            return false;
        }
        self.search_hits = hits;
        self.search_index = 0;
        ctx.request_repaint();
        true
    }

    fn step_search(&mut self, dir: isize, ctx: &egui::Context) {
        let q = self.search_query.trim().to_string();
        if q.is_empty() {
            return;
        }
        if self.search_for != q || self.search_hits.is_empty() {
            let found = self.run_search(ctx);
            if !found {
                return;
            }
            if dir < 0 {
                self.search_index = self.search_hits.len() - 1;
            }
            self.jump_to_current_hit(ctx);
            return;
        }
        let len = self.search_hits.len();
        self.search_index = (self.search_index + len + if dir >= 0 { 1 } else { len - 1 }) % len;
        self.jump_to_current_hit(ctx);
    }

    fn jump_to_current_hit(&mut self, ctx: &egui::Context) {
        if self.search_hits.is_empty() {
            return;
        }
        self.clear_selection();
        let idx = self.search_index.min(self.search_hits.len() - 1);
        let hit = self.search_hits[idx].clone();
        self.search_index = idx;
        let Some(doc) = self.doc.clone() else { return };
        let count = doc.page_count();
        if count == 0 {
            return;
        }
        let page = hit.page.min(count - 1);
        if self.is_flow() {
            self.flow_jump_to_page(page);
            ctx.request_repaint();
            return;
        } else if self.is_multi() {
            self.page = page;
            self.reset_panes_for_current_batch();
        } else if self.is_scroll() {
            let view = self.view_rect;
            let (_, ph) = self.page_size_of(page);
            let cy = hit
                .rects
                .first()
                .map(|r| (r[1] + r[3]) * 0.5)
                .unwrap_or(ph * 0.5);
            let top = self.page_tops.get(page).copied().unwrap_or(0.0) * self.zoom
                + page as f32 * SCROLL_GAP;
            let max = (self.scroll_total() - view.height()).max(0.0);
            self.scroll_y = (top + cy * self.zoom - view.height() * 0.5).clamp(0.0, max);
            self.clamp_scroll(view);
            self.refresh_current_page(view);
        } else {
            let (pw, ph) = self.page_size_of(page);
            self.page = page;
            if doc.kind == crate::book::Kind::Pdf && self.fit == Fit::Free {
                // Find-in-document keeps the fixed zoom and brings the match
                // itself into view instead of collapsing to fit-page.
                let view = self.view_rect;
                let z = self.zoom.max(1e-5);
                let vis_w = view.width() / z;
                let vis_h = view.height() / z;
                let (hit_x, hit_y) = hit
                    .rects
                    .first()
                    .map(|r| ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5))
                    .unwrap_or((pw * 0.5, ph * 0.5));
                let x = if pw <= vis_w {
                    pw * 0.5
                } else {
                    hit_x.clamp(vis_w * 0.5, pw - vis_w * 0.5)
                };
                let y = if ph <= vis_h {
                    ph * 0.5
                } else {
                    hit_y.clamp(vis_h * 0.5, ph - vis_h * 0.5)
                };
                self.center = egui::vec2(x, y);
                self.slot.note_interaction(ctx);
                self.clamp_pan(view);
            } else {
                self.fit = Fit::Page;
                self.center = egui::vec2(pw * 0.5, ph * 0.5);
                self.apply_fit(self.view_rect);
                self.slot.note_interaction(ctx);
            }
        }
        self.record_progress();
        ctx.request_repaint();
    }

    fn refresh_search_after_reflow(&mut self, old_page: usize, ctx: &egui::Context) {
        let q = self.search_query.trim().to_string();
        self.search_hits.clear();
        self.search_for.clear();
        self.search_index = 0;
        if q.is_empty() || !self.show_search {
            return;
        }
        let Some(doc) = self.doc.clone() else { return };
        if !doc.supports_search() {
            return;
        }
        let hits = doc.search(&q);
        self.search_for = q;
        if hits.is_empty() {
            return;
        }
        let idx = hits
            .iter()
            .enumerate()
            .min_by_key(|(_, h)| h.page.abs_diff(old_page))
            .map(|(i, _)| i)
            .unwrap_or(0);
        self.search_hits = hits;
        self.search_index = idx;
        self.jump_to_current_hit(ctx);
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        let colors = self.active_colors();
        let mut pages_change: Option<usize> = None;
        egui::TopBottomPanel::bottom("ketab-status")
            .frame(egui::Frame::NONE.fill(ThemeColors::egui_color(colors.chrome)).inner_margin(egui::Margin::symmetric(10, 4)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.mode == AppMode::Library {
                        ui.label(egui::RichText::new("Library").color(ThemeColors::egui_color(colors.muted)).small());
                    } else if let Some(doc) = &self.doc {
                        let (pw, ph) = doc.page_size(self.page);
                        let size = std::fs::metadata(&doc.path).map(|m| crate::util::human_bytes(m.len())).unwrap_or_default();
                        let text = if self.is_flow() {
                            let cols = self
                                .flow_state
                                .as_ref()
                                .map(|st| st.columns)
                                .unwrap_or_else(|| flow_effective_columns(self.settings.flow_columns, self.settings.flow_width));
                            let view = match self.flow_current_row().filter(|_| cols > 1) {
                                Some((row, rows, _)) => format!("  ·  view {}/{}", row + 1, rows),
                                None => String::new(),
                            };
                            format!(
                                "{}  ·  Flow  ·  {} parallel column{}{}  ·  source page {}/{}  ·  {:.0}%",
                                doc.kind.label(),
                                cols,
                                if cols == 1 { "" } else { "s" },
                                view,
                                self.page + 1,
                                doc.page_count(),
                                self.zoom * 100.0
                            )
                        } else {
                            format!("{}  ·  page {}/{}  ·  {:.0}×{:.0}  ·  {}", doc.kind.label(), self.page + 1, doc.page_count(), pw, ph, size)
                        };
                        let resp = ui.add(
                            egui::Label::new(egui::RichText::new(text).color(ThemeColors::egui_color(colors.muted)).small())
                                .truncate(),
                        );
                        if let Some((w, h)) = doc.raster_size(self.page) {
                            resp.on_hover_text(format!("Decoded image: {w}×{h} px"));
                        }
                    } else {
                        ui.label(egui::RichText::new("Ready").color(ThemeColors::egui_color(colors.muted)).small());
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.mode == AppMode::Reader && self.is_flow() {
                            let mut cols = self.settings.flow_columns.clamp(1, 8);
                            if controls::pages_dial_labeled(ui, &mut cols, "columns") {
                                pages_change = Some(cols);
                            }
                        } else {
                            let mut pages = self.per_view();
                            if controls::pages_dial(ui, &mut pages) {
                                pages_change = Some(pages);
                            }
                        }
                        ui.separator();
                        if !self.message.is_empty() {
                            ui.add(
                                egui::Label::new(egui::RichText::new(&self.message).color(ThemeColors::egui_color(colors.text)).small())
                                    .truncate(),
                            );
                        }
                        let pending = self.pool.pending();
                        if pending > 0 {
                            ui.label(egui::RichText::new(format!("rendering {pending} tiles")).color(ThemeColors::egui_color(colors.muted)).small());
                        }
                        if ui.available_width() > 60.0 {
                            ui.label(egui::RichText::new(format!("{:.0} fps", self.fps)).color(ThemeColors::egui_color(colors.muted)).small());
                        }
                    });
                });
            });
        if let Some(n) = pages_change {
            if self.is_flow() {
                self.set_flow_columns(n, ctx);
            } else {
                self.set_pages_per_view(n, ctx);
            }
        }
    }

    fn library_onboarding(&mut self, ui: &mut egui::Ui, colors: &ThemeColors) {
        let total_w = ui.available_width();
        let total_h = ui.available_height();
        let content_w = 520.0f32.min((total_w - 32.0).max(240.0));
        ui.horizontal(|ui| {
            ui.add_space(((total_w - content_w) * 0.5).max(0.0));
            ui.allocate_ui_with_layout(
                egui::vec2(content_w, total_h),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    ui.set_width(content_w);
                    ui.add_space((total_h * 0.12).clamp(24.0, 110.0));
                    let (mark, _) = ui.allocate_exact_size(egui::vec2(64.0, 64.0), egui::Sense::hover());
                    crate::logo::paint(ui.painter(), mark);
                    ui.add_space(12.0);
                    ui.heading(egui::RichText::new("Your library is off").color(ThemeColors::egui_color(colors.text)));
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(
                            "Ketab stays lightweight unless you turn the library on. When enabled, you can add books and documents, browse covers, favourite and categorise them, track reading, and import or export the whole catalogue. Everything is stored only on this computer.",
                        )
                        .color(ThemeColors::egui_color(colors.muted)),
                    );
                    ui.add_space(14.0);
                    let accent = ThemeColors::egui_color(colors.accent);
                    let on_accent = contrast_color(colors.accent);
                    if ui
                        .add(egui::Button::new(egui::RichText::new("Enable library").color(on_accent).strong()).fill(accent))
                        .on_hover_text("Turn on the optional local library")
                        .clicked()
                    {
                        self.enable_library();
                    }
                    if ui.button("Open settings").clicked() {
                        self.show_settings = true;
                    }
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("The reader itself never requires the library: open any file directly with Open.")
                            .small()
                            .color(ThemeColors::egui_color(colors.muted)),
                    );
                },
            );
        });
    }

    fn browser_window(&mut self, ctx: &egui::Context) {
        if !self.show_browser {
            return;
        }
        let colors = self.active_colors();
        // The file browser is a compact, centred dialog. Its width is fixed
        // before any child is laid out so a long current-directory path or a
        // width-filling text field can never push the title bar (and its Close
        // button) past the right edge of the application window.
        let size = open_dialog_size(ctx.screen_rect());
        let mut open = true;
        let mut chosen: Option<PathBuf> = None;
        egui::Window::new("Open a book")
            .open(&mut open)
            .anchor(
                egui::Align2::CENTER_CENTER,
                [0.0, crate::title_bar::TITLE_BAR_HEIGHT * 0.5],
            )
            .fixed_size(size)
            .resizable(false)
            .movable(true)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.set_width(size.x);
                ui.set_max_width(size.x);
                ui.set_max_height(size.y);
                ui.horizontal(|ui| {
                    if ui.button("Up").clicked() {
                        if let Some(parent) = self.browser.dir.parent().map(|p| p.to_path_buf()) {
                            self.browser.dir = parent;
                            self.browser.path_text = self.browser.dir.display().to_string();
                            self.browser.needs_refresh = true;
                        }
                    }
                    let spacing = ui.spacing().item_spacing.x;
                    let go_w = 36.0;
                    let edit_w = (ui.available_width() - go_w - spacing).max(60.0);
                    let resp = ui
                        .allocate_ui_with_layout(
                            egui::vec2(edit_w, 24.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.browser.path_text)
                                        .desired_width(edit_w),
                                )
                            },
                        )
                        .inner;
                    if ui
                        .add_sized([go_w, 24.0], egui::Button::new("Go"))
                        .clicked()
                        || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        let p = PathBuf::from(self.browser.path_text.trim());
                        if p.is_dir() {
                            self.browser.dir = p;
                            self.browser.needs_refresh = true;
                        } else if p.is_file() {
                            chosen = Some(p);
                        } else {
                            self.browser.error = Some("No such file or folder.".into());
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut self.browser.show_all, "Show all files")
                        .changed()
                    {
                        self.browser.needs_refresh = true;
                    }
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(self.browser.dir.display().to_string())
                                .color(ThemeColors::egui_color(colors.muted))
                                .small(),
                        )
                        .truncate(),
                    );
                });
                ui.separator();
                if self.browser.needs_refresh {
                    self.browser.refresh();
                }
                if let Some(err) = &self.browser.error {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }
                let list_h = ui.available_height().max(60.0);
                egui::ScrollArea::vertical()
                    .max_height(list_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let entries = self.browser.entries.clone();
                        for (path, is_dir, size) in entries {
                            let name = crate::util::file_name(&path);
                            let label = if is_dir {
                                format!("[DIR]  {name}")
                            } else {
                                format!("{name}    {}", crate::util::human_bytes(size))
                            };
                            let resp = ui.selectable_label(false, label);
                            if resp.clicked() && is_dir {
                                self.browser.dir = path.clone();
                                self.browser.path_text = path.display().to_string();
                                self.browser.needs_refresh = true;
                            }
                            if resp.double_clicked() && !is_dir {
                                chosen = Some(path.clone());
                            }
                            if resp.clicked() && !is_dir {
                                self.browser.path_text = path.display().to_string();
                            }
                        }
                    });
            });
        if !open {
            self.show_browser = false;
        }
        if let Some(path) = chosen {
            self.open_path(&path);
        }
    }

    fn help_window(&mut self, ctx: &egui::Context) {
        if !self.show_help {
            return;
        }
        let colors = self.active_colors();
        crate::help_ui::show_help_window(ctx, &mut self.show_help, &colors);
    }

    fn apply_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let colors = self.active_colors();
        let outcome = self.prefs_ui.show(
            ctx,
            &mut self.show_settings,
            &mut self.settings,
            &colors,
            &self.font_label,
            &self.data_dir,
            &self.font_downloads,
            self.font_status.as_deref(),
        );
        self.handle_prefs_actions(&outcome, ctx);
        if !self.show_settings {
            self.flush_settings();
        }
    }

    fn apply_text_settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_text_settings {
            return;
        }
        let colors = self.active_colors();
        let flow_width_before = self.settings.flow_width;
        let top_inset = if Self::is_fullscreen(ctx) {
            0.0
        } else {
            crate::title_bar::TITLE_BAR_HEIGHT
        };
        self.text_settings_ui.set_top_inset(top_inset);
        let outcome: TextSettingsOutcome = self.text_settings_ui.show(
            ctx,
            &mut self.show_text_settings,
            &mut self.settings,
            &colors,
            &self.font_label,
            &self.data_dir,
            &self.font_downloads,
            self.text_status.as_deref(),
        );
        if let Some(key) = self.text_settings_ui.take_download_request() {
            self.request_optional_font_download(&key, true, ctx);
        }
        if outcome.changed {
            self.settings.font.clamp();
            self.mark_settings_changed(Instant::now());
            if outcome.typography_changed {
                self.typography_dirty_since = Some(Instant::now());
                ctx.request_repaint_after(Duration::from_millis(240));
            } else if self.settings.flow_width != flow_width_before && self.is_flow() {
                // Width-only edit: reflow every Flow column count immediately
                // around the current passage; no EPUB reload is needed.
                let view = self.view_rect;
                let token = self.current_epub_anchor();
                self.flow_reflow(view, token, Some(self.page));
            }
        }
        if !self.show_text_settings {
            self.flush_settings();
        }
    }

    fn highlighter_window(&mut self, ctx: &egui::Context) {
        if !self.show_highlighter {
            return;
        }
        if self.mode != AppMode::Reader
            || !self
                .doc
                .as_ref()
                .is_some_and(|d| d.supports_text_selection())
        {
            self.show_highlighter = false;
            return;
        }
        let colors = self.active_colors();
        let selected = self.selection.as_ref().map(|s| s.text().to_owned());
        let top_inset = if Self::is_fullscreen(ctx) {
            0.0
        } else {
            crate::title_bar::TITLE_BAR_HEIGHT
        };
        // Sit below the real (possibly wrapped) toolbar; when collapsed, sit
        // below the floating restore button instead of covering it. On very
        // short windows pull the card up just enough to remain fully visible.
        let desired = if self.top_collapsed {
            top_inset + 52.0
        } else {
            self.top_ui_bottom
                .max(top_inset + crate::title_bar::TITLE_BAR_HEIGHT)
                + 8.0
        };
        let max_y = (ctx.screen_rect().bottom() - 250.0).max(top_inset + 44.0);
        let anchor_y = desired.min(max_y);
        let outcome = self
            .highlighter
            .show(ctx, &colors, selected.as_deref(), anchor_y);
        if let Some(rgb) = outcome.chosen {
            self.highlighter.select(rgb);
            if self.selection.is_some() {
                let _ = self.apply_highlight_color(rgb);
            }
        }
        if outcome.closed {
            self.show_highlighter = false;
        }
    }

    /// Floating restore control shown at the top-right of the enlarged view
    /// while the toolbar is collapsed. It is the same compact pill/icon button
    /// as the top-bar collapse control, and Esc does the same thing.
    fn restore_toolbar_overlay(&mut self, ctx: &egui::Context) {
        if !self.top_collapsed || self.mode != AppMode::Reader {
            return;
        }
        let colors = self.active_colors();
        let mut restore = false;
        let top_inset = if Self::is_fullscreen(ctx) {
            0.0
        } else {
            crate::title_bar::TITLE_BAR_HEIGHT
        };
        egui::Area::new(egui::Id::new("ketab-restore-toolbar"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-10.0, top_inset + 10.0))
            .show(ctx, |ui| {
                ui_kit::group(ui, &colors, |ui| {
                    if ui_kit::icon_button(
                        ui,
                        Icon::CollapseDown,
                        "Show toolbar (Esc)",
                        false,
                        true,
                        &colors,
                    )
                    .clicked()
                    {
                        restore = true;
                    }
                });
            });
        if restore {
            self.top_collapsed = false;
            ctx.request_repaint();
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context, view: egui::Rect) {
        let k = |key: egui::Key| ctx.input(|i| i.key_pressed(key));
        if k(egui::Key::F11) {
            self.toggle_fullscreen(ctx);
        }
        if k(egui::Key::Escape) {
            let full = Self::is_fullscreen(ctx);
            if self.top_collapsed {
                // Return from the enlarged reading view: restore the toolbar,
                // leave fullscreen if active, and close floating text settings.
                self.top_collapsed = false;
                self.show_text_settings = false;
                if full {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                ctx.memory_mut(|m| m.stop_text_input());
                ctx.request_repaint();
                return;
            }
            if full {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
            if self.show_browser {
                self.show_browser = false;
            } else if self.show_help {
                self.show_help = false;
            } else if self.show_text_settings {
                self.show_text_settings = false;
            } else if self.show_settings {
                self.show_settings = false;
                self.flush_settings();
            } else if self.show_highlighter {
                self.show_highlighter = false;
            } else if self.show_search {
                self.close_search(ctx);
            } else if self.selection.is_some() {
                self.clear_selection();
            }
            ctx.memory_mut(|m| m.stop_text_input());
            return;
        }
        if self.show_browser || self.show_help || self.show_settings || self.show_text_settings {
            return;
        }
        let ctrl = ctx.input(|i| i.modifiers.command && !i.modifiers.alt);
        if ctx.wants_keyboard_input() {
            return;
        }
        if ctrl && k(egui::Key::C) {
            self.copy_selection(ctx);
            return;
        }
        if ctrl && k(egui::Key::F) {
            self.open_search(ctx);
            return;
        }
        if ctrl && k(egui::Key::O) {
            self.show_browser = true;
            self.browser.needs_refresh = true;
            return;
        }
        if ctrl && k(egui::Key::Comma) {
            self.show_settings = true;
            return;
        }
        if self.mode != AppMode::Reader {
            return;
        }
        if k(egui::Key::F3) {
            let shift = ctx.input(|i| i.modifiers.shift);
            self.step_search(if shift { -1 } else { 1 }, ctx);
            return;
        }
        if ctrl {
            return;
        }
        let Some(count) = self.doc.as_ref().map(|d| d.page_count()) else {
            if k(egui::Key::O) {
                self.show_browser = true;
                self.browser.needs_refresh = true;
            }
            return;
        };
        if count == 0 {
            return;
        }
        if k(egui::Key::P) {
            self.pan_mode = !self.pan_mode;
            self.context_highlight = None;
            self.notify(if self.pan_mode {
                "Pan mode: drag to move the page. Press P to return to Select mode."
            } else {
                "Select mode: drag over text to select it. Hold Ctrl to pan."
            });
        }
        if k(egui::Key::H) {
            self.show_highlighter = !self.show_highlighter;
        }
        if k(egui::Key::C) {
            let to_scroll = if self.is_multi() || self.is_flow() {
                true
            } else {
                !self.scroll
            };
            self.set_view_mode(to_scroll, ctx);
        }
        if self.is_flow() {
            let step = view.height() * 0.9;
            if k(egui::Key::ArrowDown) || k(egui::Key::Space) || k(egui::Key::PageDown) {
                self.flow_scroll_by(step);
            }
            if k(egui::Key::ArrowUp) || k(egui::Key::PageUp) {
                self.flow_scroll_by(-step);
            }
            if k(egui::Key::ArrowRight) {
                self.turn(1);
            }
            if k(egui::Key::ArrowLeft) {
                self.turn(-1);
            }
            if k(egui::Key::Home) {
                self.flow_jump_to_page(0);
            }
            if k(egui::Key::End) {
                self.flow_jump_to_page(count - 1);
            }
        } else if self.is_scroll() {
            let step = view.height() * 0.9;
            if k(egui::Key::ArrowDown) || k(egui::Key::Space) || k(egui::Key::PageDown) {
                self.clear_selection();
                self.scroll_y += step;
            }
            if k(egui::Key::ArrowUp) || k(egui::Key::PageUp) {
                self.clear_selection();
                self.scroll_y -= step;
            }
            if k(egui::Key::ArrowRight) {
                self.goto(self.page as isize + 1);
            }
            if k(egui::Key::ArrowLeft) {
                self.goto(self.page as isize - 1);
            }
            if k(egui::Key::Home) {
                self.goto(0);
            }
            if k(egui::Key::End) {
                self.goto(count as isize - 1);
            }
            self.clamp_scroll(view);
            if self.refresh_current_page(view) {
                self.record_progress();
            }
        } else {
            if k(egui::Key::ArrowRight) || k(egui::Key::PageDown) || k(egui::Key::Space) {
                self.turn(1);
            }
            if k(egui::Key::ArrowLeft) || k(egui::Key::PageUp) {
                self.turn(-1);
            }
            if k(egui::Key::Home) {
                self.goto(0);
            }
            if k(egui::Key::End) {
                self.goto(count as isize - 1);
            }
        }
        if k(egui::Key::Plus) || k(egui::Key::Equals) {
            self.scale_zoom(1.25, view, ctx);
        }
        if k(egui::Key::Minus) {
            self.scale_zoom(1.0 / 1.25, view, ctx);
        }
        if k(egui::Key::Num0) || k(egui::Key::R) {
            self.reset_zoom(view, ctx);
        }
        if k(egui::Key::Num1) {
            self.apply_zoom_field(1.0, view, ctx);
        }
        if k(egui::Key::F) {
            self.set_fit(Fit::Page, view, None, ctx);
        }
        if k(egui::Key::W) {
            self.set_fit(Fit::Width, view, None, ctx);
        }
        if k(egui::Key::O) {
            self.show_browser = true;
            self.browser.needs_refresh = true;
        }
    }
}

impl Ketab {
    /// One complete UI frame. Kept separate from `eframe::App::update` so
    /// headless egui tests can drive the real toolbar, viewer and input path.
    fn ui_frame(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        // Optional-font workers report through a channel; drain them first so
        // progress, completion, selection and failure states are current for
        // this frame's UI. Polling never blocks on a worker.
        self.poll_font_downloads(ctx);
        // Full logical window width, independent of the document sidebar;
        // scroll-mode Fit::Width uses it so sidebar toggles never alter zoom.
        self.stable_reader_width = ctx.screen_rect().width();
        self.sync_theme(ctx);

        // Size a default window down once so it fits old/small monitors.
        if self.fit_window {
            self.fit_window = false;
            if let Some(monitor) = ctx.input(|i| i.viewport().monitor_size) {
                let monitor = monitor / ctx.pixels_per_point().max(0.1);
                let want = egui::vec2(1150.0, 880.0).min(monitor - egui::vec2(24.0, 80.0));
                let have = ctx.screen_rect().size();
                if want.x > 480.0 && want.y > 380.0 && (have.x > want.x || have.y > want.y) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(want));
                }
            }
        }

        // Custom client-side title bar: always the first top-level panel so
        // every toolbar, sidebar and reading surface sits below it.
        let title_colors = self.active_colors();
        let bar_title = if self.mode == AppMode::Library {
            "Library - Ketab".to_string()
        } else {
            match &self.doc {
                Some(doc) => format!("{} - Ketab", crate::util::file_name(&doc.path)),
                None => "Ketab".to_string(),
            }
        };
        crate::title_bar::show(ctx, &title_colors, &bar_title);

        // Drag and drop anywhere in the window opens the first dropped file.
        let dropped: Option<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()));
        if let Some(path) = dropped {
            self.open_path(&path);
        }

        self.frames += 1;
        let elapsed = self.started.elapsed().as_secs_f32();
        if elapsed > 0.5 {
            self.fps = self.frames as f32 / elapsed;
        }
        if elapsed > 3.0 {
            self.started = Instant::now();
            self.frames = 0;
        }

        // Typography edits reflow once the user pauses. This applies to both
        // Settings and the dedicated live Text settings window: dragging
        // updates continuously, and a brief pause previews the new layout.
        if let Some(ts) = self.typography_dirty_since {
            let since = now.saturating_duration_since(ts);
            let min_wait = Duration::from_millis(220);
            if since >= min_wait {
                self.apply_typography(ctx);
            } else {
                let wait = min_wait
                    .saturating_sub(since)
                    .max(Duration::from_millis(30));
                ctx.request_repaint_after(wait);
            }
        }

        if self.mode != AppMode::Reader {
            self.top_collapsed = false;
        }
        if !self.top_collapsed {
            self.top_bar(ctx);
        }
        if !self.top_collapsed
            && self.mode == AppMode::Reader
            && self.show_search
            && self.doc.is_some()
        {
            self.search_bar(ctx);
        }
        if !ctx.will_discard() {
            // Available rect now begins exactly below the top panels. Used to
            // anchor the highlighter below wrapped/tiny toolbars instead of a
            // hard-coded title-bar offset that overlapped controls.
            self.top_ui_bottom = ctx.available_rect().top();
        }
        self.status_bar(ctx);

        // Left document sidebar (contents / notes / bookmarks), before the
        // central panel reserves the remaining viewport.
        if self.mode == AppMode::Reader && self.doc.is_some() && self.doc_panel.open {
            let colors = self.active_colors();
            let count = self.doc.as_ref().map(|d| d.page_count()).unwrap_or(0);
            let mark_context = self.current_mark_context();
            let output = self.doc_panel.show(
                ctx,
                &mut self.annotations,
                &self.doc_key,
                &self.toc,
                self.page,
                count,
                &colors,
                &mark_context,
            );
            if let Some(jump) = output.jump {
                self.handle_doc_jump(jump, ctx);
            } else if let Some(page) = output.jump_to {
                self.go_to_document_page(page, ctx);
            }
        }

        let colors = self.active_colors();
        let mut library_actions: Vec<LibraryAction> = Vec::new();
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(ThemeColors::egui_color(colors.app_bg)))
            .show(ctx, |ui| match self.mode {
                AppMode::Reader => self.draw_viewer(ui, ctx),
                AppMode::Library => {
                    if self.settings.library_enabled {
                        if self.library.is_none() {
                            self.library = Some(Library::load_from(&self.data_dir));
                        }
                        if self.library.is_some() {
                            let can_return = self.doc.is_some();
                            library_actions = self.library_ui.show(
                                ui,
                                self.library.as_mut().unwrap(),
                                &colors,
                                can_return,
                            );
                        } else {
                            self.library_onboarding(ui, &colors);
                        }
                    } else {
                        self.library_onboarding(ui, &colors);
                    }
                }
            });
        for action in library_actions {
            self.handle_library_action(action);
        }
        self.restore_toolbar_overlay(ctx);

        self.handle_keys(ctx, self.view_rect);
        self.apply_settings_window(ctx);
        self.apply_text_settings_window(ctx);
        self.highlighter_window(ctx);
        self.browser_window(ctx);
        self.help_window(ctx);
        // The dimmer is a single translucent layer over the complete window.
        // Painting it last (on the topmost non-interactive order) dims the
        // title bar, toolbar, sidebars, popups and reading surface together,
        // so there is no bright frame left around a dimmed page. Because it is
        // only paint, every control underneath stays clickable and hoverable.
        self.paint_window_dimmer(ctx);

        // Expire transient status messages.
        if self.message_until.is_some_and(|t| Instant::now() >= t) {
            self.message.clear();
            self.message_until = None;
        }

        // Update the OS title only when it changes.
        let wanted_title = if self.mode == AppMode::Library {
            "Library - Ketab".to_string()
        } else {
            match &self.doc {
                Some(doc) => format!("{} - Ketab", crate::util::file_name(&doc.path)),
                None => "Ketab".to_string(),
            }
        };
        if wanted_title != self.title_shown {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(wanted_title.clone()));
            self.title_shown = wanted_title;
        }

        self.maybe_flush_debounced(now);
        if self.settings_dirty {
            ctx.request_repaint_after(Duration::from_millis(360));
        }
        if self.progress_dirty {
            ctx.request_repaint_after(Duration::from_millis(450));
        }
        if self.pdf_zoom_dirty {
            ctx.request_repaint_after(Duration::from_millis(450));
        }
        if self.pool.pending() > 0 {
            ctx.request_repaint();
        }
        if self.font_downloads.is_active() {
            // Workers have no egui context: poll periodically while downloads
            // are in flight so progress and completion appear promptly.
            ctx.request_repaint_after(Duration::from_millis(70));
        }
    }
}

impl eframe::App for Ketab {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.ui_frame(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_ID: AtomicU64 = AtomicU64::new(0);

    fn temp_data_dir(tag: &str) -> PathBuf {
        let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ketab-app-{tag}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn app_with(path: Option<PathBuf>, tag: &str) -> Ketab {
        // Never read or write the real user profile from unit tests.
        Ketab::with_settings_and_dir(path, AppSettings::default(), temp_data_dir(tag))
    }

    fn sample_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.pdf")
    }

    fn book_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.epub")
    }

    #[test]
    fn full_tile_is_not_squeezed() {
        let screen = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(256.0, 256.0));
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let (visible, uv) = crop_to_view(screen, view, full_uv()).unwrap();
        assert_eq!(visible, screen);
        assert!((uv.width() - 1.0).abs() < 1e-6);
        assert!((uv.height() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cropping_a_tile_crops_its_uvs_by_the_same_fraction() {
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(100.0, 100.0));
        let view = egui::Rect::from_min_size(egui::pos2(50.0, 25.0), egui::vec2(400.0, 400.0));
        let visible = screen.intersect(view);
        let (cropped, uv) = crop_to_view(screen, view, full_uv()).unwrap();
        assert_eq!(cropped, visible);
        assert!((uv.min.x - 0.5).abs() < 1e-6);
        assert!((uv.max.x - 1.0).abs() < 1e-6);
        assert!((uv.min.y - 0.25).abs() < 1e-6);
        assert!((uv.max.y - 1.0).abs() < 1e-6);
    }

    #[test]
    fn offscreen_tile_is_culled() {
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(100.0, 100.0));
        let view = egui::Rect::from_min_size(egui::pos2(200.0, 200.0), egui::vec2(100.0, 100.0));
        assert!(crop_to_view(screen, view, full_uv()).is_none());
    }

    #[test]
    fn page_edge_tile_stops_at_the_page() {
        let q = tiles::quantize(1.0);
        let r = page_tile_rect(q, 2, 0, 595.0, 842.0).unwrap();
        assert!((r.min.x - 512.0).abs() < 1e-6);
        assert!((r.max.x - 595.0).abs() < 1e-6);
        assert!(page_tile_rect(q, 3, 0, 595.0, 842.0).is_none());
    }

    #[test]
    fn device_scale_quantization_is_exact_enough() {
        for d in [
            0.15f32, 0.37, 0.556, 0.8, 1.0, 1.0694, 1.142, 1.25, 2.0, 7.9,
        ] {
            let back = tiles::scale_of(tiles::quantize(d));
            assert!((back - d).abs() / d < 5e-5, "scale {d} -> {back}");
            // Even 64 tiles away the cumulative drift stays far below 0.2 px.
            assert!((back - d).abs() * 256.0 * 64.0 < 0.2, "tile drift for {d}");
        }
    }

    #[test]
    fn zoom_keeps_old_layer_until_settled_then_switches_once() {
        let ctx = egui::Context::default();
        let t0 = Instant::now();
        let mut slot = ScaleSlot::default();
        // First use settles immediately at the desired scale.
        assert_eq!(slot.settle(1024, t0, &ctx), (1024, true, true));
        // A new zoom keeps painting the old scale and does not request tiles.
        slot.pending_since = Some(t0);
        let (q, allow, switched) = slot.settle(2048, t0 + Duration::from_millis(20), &ctx);
        assert_eq!((q, allow, switched), (1024, false, false));
        // After the quiet period it switches to the sharp target scale once.
        let (q, allow, switched) = slot.settle(2048, t0 + Duration::from_millis(200), &ctx);
        assert_eq!((q, allow, switched), (2048, true, true));
        // Staying at the target is stable.
        assert_eq!(
            slot.settle(2048, t0 + Duration::from_millis(220), &ctx),
            (2048, true, false)
        );
    }

    #[test]
    fn zoom_percentage_is_directly_editable_and_clamped() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(sample_path()), "zoom");
        assert!(app.doc.is_some());
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 700.0));
        app.view_rect = view;
        app.apply_zoom_field(1.37, view, &ctx);
        assert!(
            (app.current_zoom_display() - 1.37).abs() < 1e-5,
            "edited zoom should be exact"
        );
        assert_eq!(app.fit, Fit::Free);
        app.apply_zoom_field(0.001, view, &ctx);
        assert!((app.current_zoom_display() - MIN_ZOOM).abs() < 1e-6);
        app.apply_zoom_field(99999.0, view, &ctx);
        assert!((app.current_zoom_display() - MAX_ZOOM).abs() < 1e-3);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    fn scroll_app() -> Ketab {
        let mut app = app_with(Some(sample_path()), "scroll");
        assert!(app.doc.is_some(), "sample.pdf must open");
        app.scroll = true;
        app.rebuild_layout();
        app
    }

    #[test]
    fn scroll_layout_stacks_pages_in_order() {
        let app = scroll_app();
        let n = app.doc.as_ref().unwrap().page_count();
        assert!(n >= 2);
        assert_eq!(app.page_tops.len(), n);
        assert_eq!(app.page_tops[0], 0.0);
        let h0 = app.page_size_of(0).1;
        assert!((app.page_tops[1] - h0).abs() < 0.01);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn scroll_total_is_the_whole_column() {
        let app = scroll_app();
        let n = app.doc.as_ref().unwrap().page_count();
        let mut want = 0.0;
        for i in 0..n {
            want += app.page_size_of(i).1 * app.zoom;
        }
        want += (n - 1) as f32 * SCROLL_GAP;
        assert!((app.scroll_total() - want).abs() < 0.5);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn every_page_can_be_scrolled_to() {
        let mut app = scroll_app();
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 700.0));
        app.view_rect = view;
        app.fit = Fit::Width;
        app.apply_fit(view);
        let n = app.doc.as_ref().unwrap().page_count();
        for i in 0..n {
            app.scroll_to_page(i);
            app.clamp_scroll(view);
            let under_centre = app.scroll_anchor(view.center(), view).map(|(p, _)| p);
            assert_eq!(
                under_centre,
                Some(i),
                "page {i} should sit under the viewport centre"
            );
        }
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn double_click_scroll_reset_keeps_reading_position() {
        let ctx = egui::Context::default();
        let mut app = scroll_app();
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 700.0));
        app.view_rect = view;
        app.zoom = 0.7;
        app.fit = Fit::Free;
        app.center.x = 0.0;
        app.scroll_to_page(1);
        app.clamp_scroll(view);
        let anchor = view.center();
        let before = app
            .scroll_anchor(anchor, view)
            .expect("anchor before reset");
        assert_eq!(before.0, 1, "test must start on page 2, not the first page");
        // Equivalent to a double-click in scroll mode.
        app.set_fit(Fit::Width, view, Some(anchor), &ctx);
        let after = app.scroll_anchor(anchor, view).expect("anchor after reset");
        assert_eq!(after.0, before.0, "reset must not jump to another page");
        assert!(
            (after.1 - before.1).abs() < 0.01,
            "page point under cursor should stay put: {before:?} -> {after:?}"
        );
        assert!(app.scroll_y > 0.0, "view must not jump back to the top");
        assert!((app.zoom - ((view.width() - 8.0) / app.page_size().0)).abs() < 1e-4);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn scroll_zoom_out_keeps_the_same_passage_and_page() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "scrollzoom");
        app.scroll = true;
        app.rebuild_layout();
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 720.0));
        app.view_rect = view;
        app.center.x = 0.0;
        app.zoom = 0.73;
        app.fit = Fit::Free;
        // Deep in the synthetic fixture, like the reported page-71-at-73% situation.
        let deep_page = (app.doc.as_ref().unwrap().page_count() * 3 / 4).max(2);
        app.scroll_to_page(deep_page);
        app.scroll_y += 120.0;
        app.clamp_scroll(view);
        app.refresh_current_page(view);
        let before_page = app.page;
        let pos = view.center();
        let before = app
            .scroll_anchor(pos, view)
            .expect("passage under viewport centre");
        assert_eq!(
            before.0, before_page,
            "status page should match the passage at the centre"
        );
        assert_eq!(before_page, deep_page, "test must start deep in the book");

        // The top-bar zoom-out button: 73% -> 58.4%, anchored at viewport centre.
        app.scale_zoom(1.0 / 1.25, view, &ctx);
        assert!(
            (app.zoom - 0.584).abs() < 0.002,
            "zoom should decrease to ~58%, got {}",
            app.zoom
        );
        let after = app
            .scroll_anchor(pos, view)
            .expect("passage after zoom out");
        assert_eq!(
            after.0, before_page,
            "zoom out must not jump to a later page"
        );
        assert!(
            (after.1 - before.1).abs() < 0.002,
            "same passage must stay under centre: {before:?} -> {after:?}"
        );
        assert_eq!(
            app.page, before_page,
            "status page must stay on the passage being read"
        );

        // Editable zoom field: 73% -> 58% anchored the same way.
        app.scroll_set_zoom(0.73, Some(pos), view);
        let at73 = app.scroll_anchor(pos, view).unwrap();
        app.apply_zoom_field(0.58, view, &ctx);
        let at58 = app.scroll_anchor(pos, view).unwrap();
        assert_eq!(
            at58.0, at73.0,
            "typing 58% from 73% must keep the same page"
        );
        assert!(
            (at58.1 - at73.1).abs() < 0.002,
            "typed zoom must keep the passage fixed"
        );
        assert_eq!(app.page, at73.0);

        // Zoom in again from 58% -> 73% also stays on the passage.
        app.apply_zoom_field(0.73, view, &ctx);
        let back = app.scroll_anchor(pos, view).unwrap();
        assert_eq!(back.0, at58.0);
        assert!((back.1 - at58.1).abs() < 0.002);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn grid_shows_requested_pages_and_steps_by_that_number() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "grid");
        assert!(app.doc.is_some(), "test EPUB must open");
        assert!(app.doc.as_ref().unwrap().page_count() >= 12);
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1100.0, 760.0));
        app.view_rect = view;
        app.set_pages_per_view(3, &ctx);
        assert!(app.is_multi());
        let grid = app.grid_layout(view).expect("grid layout");
        assert_eq!(grid.cells.len(), 3, "three pages should be open together");
        app.last_grid = Some(grid);
        app.page = 0;
        app.turn(1);
        assert_eq!(app.page, 3, "next should open the next three pages");
        app.turn(1);
        assert_eq!(app.page, 6);
        app.turn(-1);
        assert_eq!(app.page, 3);
        app.goto(7);
        assert_eq!(app.batch_start(7), 6);
        app.turn(1);
        assert_eq!(app.page, 9);
        app.turn(-1);
        assert_eq!(app.page, 6);
        // Changing the dial re-batches around the current page.
        app.set_pages_per_view(2, &ctx);
        assert_eq!(app.batch_start(6), 6);
        let grid = app.grid_layout(view).unwrap();
        assert_eq!(grid.cells.len(), 2);
        app.last_grid = Some(grid);
        app.turn(1);
        assert_eq!(app.page, 8);
        // Back to single page: the grid disappears, current page is kept.
        app.set_pages_per_view(1, &ctx);
        assert!(!app.is_multi());
        assert_eq!(app.page, 8);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn grid_panes_zoom_independently_and_reset_all() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "panezoom");
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1100.0, 760.0));
        app.view_rect = view;
        app.page = 0;
        app.set_pages_per_view(3, &ctx);
        let grid = app.grid_layout(view).unwrap();
        app.last_grid = Some(grid);
        let base0 = app.pane_base_zoom(0);
        let base1 = app.pane_base_zoom(1);
        app.zoom_pane_by(0, 2.0, Some(app.pane_cell(0).center()), &ctx);
        assert!((app.pane_zoom[0] - 2.0).abs() < 1e-5);
        assert!(
            (app.pane_zoom[1] - 1.0).abs() < 1e-5,
            "other panes must keep their own zoom"
        );
        assert!((app.pane_effective_zoom(0) - base0 * 2.0).abs() < 1e-4);
        app.zoom_pane_by(1, 1.5, None, &ctx);
        assert!((app.pane_zoom[1] - 1.5).abs() < 1e-5);
        assert!((app.pane_effective_zoom(1) - base1 * 1.5).abs() < 1e-4);
        // Zooming out below fit-all is clamped so every page stays visible.
        app.zoom_pane_by(0, 0.1, None, &ctx);
        assert!((app.pane_zoom[0] - 1.0).abs() < 1e-6);
        app.reset_all_panes_fit(&ctx);
        assert!((app.pane_zoom[1] - 1.0).abs() < 1e-6);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn search_has_next_and_previous_matches() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "search");
        app.show_search = true;
        app.search_query = "amber".into();
        let found = app.run_search(&ctx);
        assert!(found, "fixture EPUB should contain amber");
        let total = app.search_hits.len();
        assert!(total >= 2);
        app.jump_to_current_hit(&ctx);
        assert_eq!(app.search_index, 0);
        assert_eq!(
            app.page,
            app.search_hits[0]
                .page
                .min(app.doc.as_ref().unwrap().page_count() - 1)
        );
        app.step_search(1, &ctx);
        assert_eq!(app.search_index, 1);
        app.step_search(-1, &ctx);
        assert_eq!(app.search_index, 0);
        app.step_search(-1, &ctx);
        assert_eq!(app.search_index, total - 1);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn repaired_batch_start_and_tile_geometry() {
        // Whole-pixel bounds with no gaps are what make a texture land 1:1.
        let (page_w, page_h, tile) = (1043.0f32, 813.0f32, tiles::TILE_PX as f32);
        let cols = (page_w / tile).ceil() as u16;
        let mut x = 0.0f32;
        for tx in 0..cols {
            let b = page_tile_rect(tiles::quantize(1.0), tx, 0, page_w, page_h).unwrap();
            assert!(
                (b.min.x - x).abs() < 0.01,
                "tile {tx} must start where the previous ended"
            );
            assert!(b.min.y == 0.0 && b.max.y > 0.0 && b.max.y <= page_h + 0.01);
            x = b.max.x;
        }
        assert!(
            (x - page_w).abs() < 0.01,
            "last tile must reach the page edge"
        );
    }

    #[test]
    fn double_click_in_scroll_view_resets_size_without_jumping_to_page_one() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "doubleclick");
        app.scroll = true;
        app.rebuild_layout();
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 700.0));
        app.view_rect = view;
        app.zoom = 1.8;
        app.fit = Fit::Free;
        app.center.x = 0.0;
        // Put the viewport well inside the book, then zoomed in.
        app.scroll_to_page(5);
        app.scroll_y += 600.0;
        app.clamp_scroll(view);
        app.refresh_current_page(view);
        let pointer = egui::pos2(450.0, 350.0);
        let before = app
            .scroll_anchor(pointer, view)
            .expect("anchor deep in the book");
        assert!(
            before.0 >= 4,
            "test must not start near page one: {:?}",
            before
        );

        let press = egui::Event::PointerButton {
            pos: pointer,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        };
        let release = egui::Event::PointerButton {
            pos: pointer,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        };
        let mut run = |events: Vec<egui::Event>, time: f64| {
            let raw = egui::RawInput {
                screen_rect: Some(view),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let (rect, response) =
                        ui.allocate_exact_size(view.size(), egui::Sense::click_and_drag());
                    app.scroll_input(&response, rect, ctx);
                });
            });
        };
        run(vec![egui::Event::PointerMoved(pointer)], 1.00);
        run(vec![], 1.04);
        run(vec![press.clone()], 1.10);
        run(vec![release.clone()], 1.12);
        run(vec![], 1.15);
        run(vec![press], 1.22);
        run(vec![release], 1.24);
        run(vec![], 1.30);

        assert_eq!(
            app.fit,
            Fit::Width,
            "rapid clicks must trigger the fit-width reset"
        );
        let fitted = (view.width() - 8.0) / app.page_size().0;
        assert!(
            (app.zoom - fitted).abs() < 0.01,
            "zoom should reset to fit width: {} vs {}",
            app.zoom,
            fitted
        );
        assert!(
            app.scroll_y > 0.0,
            "scroll offset must never reset to the top"
        );
        let after = app
            .scroll_anchor(pointer, view)
            .expect("anchor after reset");
        assert_eq!(after.0, before.0, "the page under the cursor must stay put");
        assert!(
            (after.1 - before.1).abs() < 0.02,
            "reading point must stay put: {before:?} -> {after:?}"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn old_pc_profile_is_lighter_than_balanced_and_quality() {
        let (low_tiles, low_keep) = tile_caps(EffPerf::Low);
        let (bal_tiles, bal_keep) = tile_caps(EffPerf::Balanced);
        let (high_tiles, _) = tile_caps(EffPerf::High);
        assert!(low_tiles < bal_tiles && bal_tiles < high_tiles);
        assert!(low_keep < bal_keep);
        assert_eq!(low_tiles, 96, "low-memory tile budget stays around 25 MB");
        assert_eq!(
            worker_count(EffPerf::Low),
            1,
            "low-memory mode leaves CPU for the UI"
        );
    }

    #[test]
    fn typography_changes_reflow_epub_and_keep_relative_position() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "reflow");
        let old_count = app.doc.as_ref().unwrap().page_count();
        app.page = old_count / 2;
        app.fit = Fit::Page;
        app.settings.font.size = 40.0;
        app.settings.font.line_spacing = 1.8;
        app.settings.font.letter_spacing = 0.4;
        app.settings.font.paragraph_spacing = 10.0;
        app.apply_typography(&ctx);
        let new_count = app.doc.as_ref().unwrap().page_count();
        assert!(
            new_count > old_count,
            "larger text should need more pages: {old_count} -> {new_count}"
        );
        assert!((app.epub_style.font_size - 40.0).abs() < 1e-6);
        assert!((app.epub_style.line_spacing - 1.8).abs() < 1e-6);
        assert!((app.epub_style.letter_spacing - 0.4).abs() < 1e-6);
        let ratio = app.page as f32 / (new_count.saturating_sub(1)) as f32;
        assert!(
            (ratio - 0.5).abs() < 0.08,
            "reading position should stay near the middle, got {ratio}"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn switching_theme_invalidates_only_when_render_palette_changes() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(sample_path()), "theme");
        app.sync_theme(&ctx);
        let before = app.epoch;
        // Night -> Dark sepia changes paper/ink, so cached tiles must refresh.
        app.settings.theme = crate::theme::ThemePreset::Night;
        app.sync_theme(&ctx);
        let night_epoch = app.epoch;
        assert!(night_epoch > before);
        assert_eq!(app.applied_style, app.settings.render_style());
        app.settings.theme = crate::theme::ThemePreset::DarkSepia;
        app.sync_theme(&ctx);
        assert!(app.epoch > night_epoch);
        let stable = app.epoch;
        // A second sync with no change must not throw away cached tiles.
        app.sync_theme(&ctx);
        assert_eq!(app.epoch, stable);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn text_contrast_refreshes_tiles_without_touching_theme_or_layout() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(sample_path()), "contrast-cache");
        app.sync_theme(&ctx);
        let theme_before = app.applied_theme;
        let before = app.epoch;
        let pages_before = app.doc.as_ref().unwrap().page_count();
        let layout_before = app.doc.clone().unwrap();
        app.settings.text_contrast = 50;
        app.sync_theme(&ctx);
        assert!(
            app.epoch > before,
            "a contrast-only edit must regenerate cached tiles"
        );
        assert_eq!(app.applied_style, app.settings.render_style());
        assert_eq!(
            app.applied_theme, theme_before,
            "the chrome theme itself did not change"
        );
        assert_eq!(
            app.settings.colors(),
            ThemeColors::preset(crate::theme::ThemePreset::Day)
        );
        assert_eq!(
            app.doc.as_ref().unwrap().page_count(),
            pages_before,
            "contrast is rendering-only, never a reflow"
        );
        assert!(Arc::ptr_eq(&layout_before, app.doc.as_ref().unwrap()));
        let stable = app.epoch;
        app.sync_theme(&ctx);
        assert_eq!(
            app.epoch, stable,
            "identical contrast must not invalidate twice"
        );
        // Dimming is a paint overlay and needs no tile work.
        app.settings.dim_percent = 40;
        app.sync_theme(&ctx);
        assert_eq!(
            app.epoch, stable,
            "dimmer alone must never clear rendered tiles"
        );
        // Raising to pure-black ink at full strength invalidates once more.
        app.settings.text_contrast = 100;
        app.sync_theme(&ctx);
        assert!(app.epoch > stable);
        assert_eq!(app.applied_style.ink, [0, 0, 0]);
        // Returning to the original palette restores the exact baseline style.
        app.settings.text_contrast = 0;
        app.sync_theme(&ctx);
        assert_eq!(app.applied_style, app.settings.colors().render_style());
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    fn flow_app(tag: &str) -> Ketab {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), tag);
        app.view_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1180.0, 740.0));
        app.enter_flow(&ctx);
        app.flow_update(app.view_rect, &ctx, Instant::now());
        app
    }

    fn flow_world_at_screen(app: &Ketab, view: egui::Rect, point: egui::Pos2) -> (f32, f32) {
        let st = app.flow_state.as_ref().expect("flow state");
        let z = app.zoom.max(1e-5);
        (
            st.camera_x + (point.x - view.min.x) / z,
            st.camera_y + (point.y - view.min.y) / z,
        )
    }

    fn flow_ptr(app: &Ketab) -> usize {
        Arc::as_ptr(&app.flow_state.as_ref().expect("flow state").layout) as usize
    }

    fn flow_limits(app: &Ketab, view: egui::Rect) -> (f32, f32, f32, f32) {
        let st = app.flow_state.as_ref().expect("flow state");
        flow_camera_limits(&st.layout, st.fit_zoom, st.flow_width, view, app.zoom)
    }

    fn flow_pos_rect(app: &Ketab, view: egui::Rect, pos: FlowPos) -> Option<egui::Rect> {
        let st = app.flow_state.as_ref()?;
        let layout = &st.layout;
        let n = layout.columns.max(1);
        let row = pos.column / n;
        if n > 1 && row != st.row {
            return None;
        }
        let z = app.zoom.max(1e-5);
        let fit = st.fit_zoom.max(1e-5);
        let c = pos.column % n;
        let world_x = c as f32 * (layout.col_w + flow_gutter_for(st.flow_width) / fit);
        let world_y = if n > 1 {
            pos.y
        } else {
            row as f32 * (layout.col_h + flow_row_gap_for(st.flow_width) / fit) + pos.y
        };
        let min = egui::pos2(
            view.min.x + (world_x - st.camera_x) * z,
            view.min.y + (world_y - st.camera_y) * z,
        );
        Some(egui::Rect::from_min_size(
            min,
            egui::vec2(layout.col_w * z, pos.height.max(1.0) * z),
        ))
    }

    /// True when two Flow layouts differ in pagination or in at least one
    /// block position. Used to prove typography changes real line/paragraph
    /// geometry even when the final column count happens to be unchanged.
    fn flow_layout_moved(before: &FlowLayout, after: &FlowLayout) -> bool {
        if before.col_w != after.col_w
            || before.col_h != after.col_h
            || before.column_count != after.column_count
            || before.total_words != after.total_words
        {
            return true;
        }
        (0..before.total_words).any(|word| {
            let a = before.locate_word(word);
            let b = after.locate_word(word);
            match (a, b) {
                (Some(a), Some(b)) => {
                    a.column != b.column
                        || (a.y - b.y).abs() > 0.01
                        || (a.height - b.height).abs() > 0.01
                }
                (None, None) => false,
                _ => true,
            }
        })
    }

    #[test]
    fn flow_mode_builds_whole_screen_text_columns_and_renders_virtual_tiles() {
        let ctx = egui::Context::default();
        let mut app = flow_app("flow-enter");
        let view = app.view_rect;
        assert!(app.is_flow() && !app.is_multi() && !app.is_scroll());
        let st = app.flow_state.as_ref().expect("flow layout built");
        assert_eq!(st.layout.columns, 1);
        assert_eq!(
            st.layout.rows, st.layout.column_count,
            "one column per row in single-column Flow"
        );
        assert!(
            st.layout.column_count > 3,
            "fixture book creates several screen blocks"
        );
        assert!(st.layout.total_words > 500);
        assert!((st.fit_zoom - FLOW_DEFAULT_ZOOM_SINGLE).abs() < 0.01);
        assert!(
            (app.zoom - st.fit_zoom).abs() < 1e-5,
            "initial camera is fitted"
        );
        let doc = app.doc.clone().unwrap();
        assert!(
            doc.current_flow_layout().is_some(),
            "layout is published for worker tiles"
        );
        let (col_w, col_h) = (st.layout.col_w, st.layout.col_h);
        let single_column_count = st.layout.column_count;
        let single_layout = st.layout.clone();
        // The first virtual page is the cover image drawn inline on the paper background.
        let c = doc.render_tile_styled(
            (FLOW_PAGE_BIT | 0) as usize,
            raster::Rect::new(0.0, 0.0, col_w, col_h),
            0.35,
            (col_w * 0.35) as usize,
            (col_h * 0.35) as usize,
            RenderStyle::default(),
        );
        assert!(
            c.px.iter().any(|&p| p != u32::MAX),
            "flow column tile must contain rendered content"
        );

        // The bottom-right dial controls parallel columns in Flow mode.
        app.set_flow_columns(3, &ctx);
        let st3 = app.flow_state.as_ref().unwrap();
        assert_eq!(st3.layout.columns, 3);
        assert_eq!(st3.layout.rows, st3.layout.column_count.div_ceil(3));
        assert_eq!(app.settings.flow_columns, 3);
        assert_eq!(
            app.settings.pages_per_view, 1,
            "Flow columns must not silently enable the page grid"
        );
        assert!(
            !Arc::ptr_eq(&st3.layout, &single_layout),
            "column change builds a new layout while the old one is alive"
        );
        // More narrow parallel columns than a single full-width column; a
        // non-custom column change starts at the new fitted scale.
        assert!(st3.layout.column_count >= single_column_count);
        assert!(st3.layout.col_w < col_w);
        assert!((app.zoom - st3.fit_zoom).abs() < 1e-5);
        assert!((st3.fit_zoom - FLOW_DEFAULT_ZOOM_MULTI).abs() < 0.01);
        assert!(doc.current_flow_layout().is_some());
        let _ = view;
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn flow_single_pure_zoom_is_camera_only_and_preserves_layout_cursor_page_and_tiles() {
        let ctx = egui::Context::default();
        let mut app = flow_app("flow-pure-zoom");
        let view = app.view_rect;
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() * 2 / 3);
        let st = app.flow_state.as_ref().unwrap();
        assert!(
            (app.zoom - FLOW_DEFAULT_ZOOM_SINGLE).abs() < 0.01,
            "single Flow defaults to a comfortable fitted size"
        );
        let layout_ptr = flow_ptr(&app);
        let (col_w, col_h, columns, rows, col_count) = (
            st.layout.col_w,
            st.layout.col_h,
            st.layout.columns,
            st.layout.rows,
            st.layout.column_count,
        );
        let fit = st.fit_zoom;
        let cursor = st
            .cursor
            .clone()
            .expect("jumped Flow has a semantic cursor");
        let token = app
            .current_epub_anchor()
            .expect("cursor supplies canonical anchor");
        assert_eq!(token, cursor.token);
        let page = app.page;
        let epoch = app.epoch;
        let marker_q = tiles::quantize(app.zoom);
        let marker_key = TileKey {
            epoch,
            page: (FLOW_PAGE_BIT | (cursor.pos.column as u32)) as usize as u32,
            scale_q: marker_q,
            tx: u16::MAX,
            ty: u16::MAX,
        };
        let marker_tex = ctx.load_texture(
            "flow-zoom-cache-marker",
            egui::ColorImage {
                size: [1, 1],
                pixels: vec![egui::Color32::WHITE],
            },
            egui::TextureOptions::LINEAR,
        );
        app.tiles.insert(
            marker_key,
            TileEntry {
                tex: marker_tex,
                used: app.tick,
            },
        );
        assert!(cursor.pos.word > 300, "jump should land deep in the book");
        let initial_progress = app.view_progress(view);

        for target in [fit * 1.8, fit * 0.55, fit * 2.4, fit * 0.8, fit * 1.25] {
            app.flow_set_zoom(target, view, &ctx);
            assert!(
                (app.zoom - target).abs() < 1e-4,
                "zoom {target} lands immediately without a reflow delay"
            );
            app.flow_update(view, &ctx, Instant::now() + Duration::from_millis(250));
            let st = app.flow_state.as_ref().unwrap();
            assert_eq!(
                flow_ptr(&app),
                layout_ptr,
                "zoom must reuse the exact layout allocation"
            );
            assert_eq!(
                (
                    st.layout.col_w,
                    st.layout.col_h,
                    st.layout.columns,
                    st.layout.rows,
                    st.layout.column_count
                ),
                (col_w, col_h, columns, rows, col_count)
            );
            assert_eq!(st.fit_zoom, fit, "the fitted baseline is fixed");
            assert_eq!(
                app.epoch, epoch,
                "pure zoom never invalidates the tile generation"
            );
            assert!(
                app.tiles.contains_key(&marker_key),
                "pure zoom must not clear cached tiles"
            );
            assert_eq!(
                st.cursor.as_ref(),
                Some(&cursor),
                "logical cursor is unchanged by magnification"
            );
            assert_eq!(
                app.page, page,
                "displayed source page is stable while zooming"
            );
            assert_eq!(app.current_epub_anchor().as_deref(), Some(token.as_str()));
            assert!(
                (app.view_progress(view) - initial_progress).abs() < 1e-6,
                "progress follows the cursor, not the camera"
            );
            assert!(app.flow_zoom_custom);
        }

        let before_reset_ptr = flow_ptr(&app);
        let before_reset_cursor = app.flow_state.as_ref().unwrap().cursor.clone();
        app.flow_reset_default_zoom(view, &ctx);
        app.flow_update(view, &ctx, Instant::now() + Duration::from_millis(250));
        let st = app.flow_state.as_ref().unwrap();
        assert!(
            (app.zoom - fit).abs() < 1e-6,
            "Reset returns to the layout's fitted scale"
        );
        assert_eq!(flow_ptr(&app), before_reset_ptr, "Reset is camera-only");
        assert_eq!(st.cursor, before_reset_cursor);
        assert_eq!(app.page, page);
        assert_eq!(app.epoch, epoch);
        assert!(app.tiles.contains_key(&marker_key));
        assert!(!app.flow_zoom_custom);
        // A second reset is idempotent and still never touches the layout.
        app.flow_reset_default_zoom(view, &ctx);
        assert_eq!(flow_ptr(&app), layout_ptr);
        assert_eq!(app.epoch, epoch);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn flow_focal_pointer_and_toolbar_zoom_preserve_world_point_and_cursor_for_all_modes() {
        let ctx = egui::Context::default();
        for columns in [1usize, 2, 5, 8] {
            let mut app = flow_app(&format!("flow-focal-{columns}"));
            let view = app.view_rect;
            if columns > 1 {
                app.set_flow_columns(columns, &ctx);
            }
            app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
            let fit = app.flow_state.as_ref().unwrap().fit_zoom;
            let cursor = app.flow_state.as_ref().unwrap().cursor.clone().unwrap();
            let page = app.page;
            let ptr = flow_ptr(&app);
            let epoch = app.epoch;

            // Pointer-centred magnification (wheel/pinch focal path). Pick an
            // interior point so the camera does not hit a clamp.
            let pointer = egui::pos2(
                view.min.x + view.width() * 0.56,
                view.min.y + view.height() * 0.46,
            );
            let world_before = flow_world_at_screen(&app, view, pointer);
            app.flow_zoom_at(app.zoom * 1.8, Some(pointer), view, &ctx);
            assert!(app.zoom > fit * 1.7);
            let world_after = flow_world_at_screen(&app, view, pointer);
            assert!((world_after.0 - world_before.0).abs() < 0.03 && (world_after.1 - world_before.1).abs() < 0.03,
                "column {columns}: world point under pointer must stay fixed: {world_before:?} -> {world_after:?}");
            assert_eq!(flow_ptr(&app), ptr);
            assert_eq!(app.epoch, epoch);
            assert_eq!(
                app.flow_state.as_ref().unwrap().cursor.as_ref(),
                Some(&cursor)
            );
            assert_eq!(app.page, page);

            // Reset is camera-only and homes the cursor. Toolbar/keyboard zoom
            // then pivots on the visible reading focus, not on a rebuilt layout.
            app.flow_reset_default_zoom(view, &ctx);
            assert!((app.zoom - fit).abs() < 1e-6);
            assert_eq!(
                app.flow_state.as_ref().unwrap().cursor.as_ref(),
                Some(&cursor)
            );
            assert_eq!(app.page, page);
            let focus = app.flow_reading_focus_screen(app.flow_state.as_ref().unwrap(), view);
            let focus_world_before = flow_world_at_screen(&app, view, focus);
            app.flow_set_zoom(fit * 1.6, view, &ctx);
            let focus_world_after = flow_world_at_screen(&app, view, focus);
            assert!((app.zoom - fit * 1.6).abs() < 1e-4);
            assert!((focus_world_after.0 - focus_world_before.0).abs() < 0.03 && (focus_world_after.1 - focus_world_before.1).abs() < 0.03,
                "column {columns}: toolbar zoom keeps the reading focus fixed: {focus_world_before:?} -> {focus_world_after:?}");
            assert_eq!(flow_ptr(&app), ptr);
            assert_eq!(app.epoch, epoch);
            assert_eq!(
                app.flow_state.as_ref().unwrap().cursor.as_ref(),
                Some(&cursor)
            );
            assert_eq!(app.page, page);
            // Any later reading movement may replace the cursor; a pure zoom
            // immediately after it must preserve the new cursor and layout.
            let moved_cursor = app.flow_state.as_ref().unwrap().cursor.clone().unwrap();
            let moved_page = app.page;
            app.flow_set_zoom(fit * 0.7, view, &ctx);
            assert_eq!(
                app.flow_state.as_ref().unwrap().cursor.as_ref(),
                Some(&moved_cursor)
            );
            assert_eq!(app.page, moved_page);
            assert_eq!(flow_ptr(&app), ptr);
            let _ = std::fs::remove_dir_all(&app.data_dir);
        }
    }

    #[test]
    fn flow_zoom_is_spacing_invariant_and_each_text_setting_reflows_the_typography() {
        let ctx = egui::Context::default();
        let mut app = flow_app("flow-typography-separation");
        let view = app.view_rect;
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() * 2 / 3);
        let token = app.current_epub_anchor().expect("Flow cursor token");
        let original_ptr = flow_ptr(&app);
        // Magnification never alters block geometry or spacing.
        for target in [
            app.zoom * 1.7,
            app.zoom * 0.65,
            app.zoom * 2.2,
            app.zoom * 0.9,
        ] {
            app.flow_set_zoom(target, view, &ctx);
            assert_eq!(flow_ptr(&app), original_ptr);
            assert_eq!(app.current_epub_anchor().as_deref(), Some(token.as_str()));
        }
        app.flow_set_zoom(2.0, view, &ctx);
        let custom_zoom = app.zoom;
        let mut previous_layout = app.flow_state.as_ref().unwrap().layout.clone();
        let changes: [(&str, fn(&mut FontSettings)); 4] = [
            ("font size", |f| f.size = 40.0),
            ("line spacing", |f| f.line_spacing = 1.8),
            ("letter spacing", |f| f.letter_spacing = 0.8),
            ("paragraph spacing", |f| f.paragraph_spacing = 12.0),
        ];
        for (name, change) in changes {
            let before_zoom = app.zoom;
            let before_epoch = app.epoch;
            change(&mut app.settings.font);
            app.apply_typography(&ctx);
            assert!(app.is_flow());
            let st = app.flow_state.as_ref().unwrap();
            assert!(
                !Arc::ptr_eq(&st.layout, &previous_layout),
                "{name}: typography must publish a fresh layout"
            );
            assert!(
                app.epoch > before_epoch,
                "{name}: typography invalidates old raster tiles"
            );
            assert!(
                flow_layout_moved(&previous_layout, &st.layout),
                "{name}: typography must change pagination or block spacing"
            );
            assert!(
                st.layout.column_count >= previous_layout.column_count,
                "{name}: larger spacing/type never needs fewer blocks: {} -> {}",
                previous_layout.column_count,
                st.layout.column_count
            );
            assert!(
                (app.zoom - custom_zoom).abs() < 1e-4,
                "{name}: custom physical zoom survives reflow ({before_zoom} -> {})",
                app.zoom
            );
            assert!(app.flow_zoom_custom);
            assert_eq!(
                st.cursor.as_ref().map(|c| c.token.as_str()),
                Some(token.as_str()),
                "{name}: canonical reading cursor survives"
            );
            assert_eq!(app.current_epub_anchor().as_deref(), Some(token.as_str()));
            let pos = st
                .layout
                .locate_anchor(&token)
                .expect("token locates in reflowed layout");
            assert!(
                (app.page as isize
                    - pos
                        .source_page
                        .min(app.doc.as_ref().unwrap().page_count() - 1)
                        as isize)
                    .abs()
                    <= 2,
                "{name}: page follows the relocated passage"
            );
            // The fitted frame width still comes from viewport/fit_zoom, not
            // from the custom camera zoom.
            let expected_col_w = ((view.width() - 2.0 * FLOW_SIDE_PAD).max(100.0) / st.fit_zoom)
                .clamp(
                    FLOW_MIN_COL_W,
                    app.flow_max_col_w_for(view, st.layout.columns),
                );
            assert!(
                (st.layout.col_w - expected_col_w).abs() < 0.02,
                "{name}: measure was not reflowed using camera zoom"
            );
            previous_layout = st.layout.clone();
            let preserved_ptr = flow_ptr(&app);
            let preserved_cursor = st.cursor.clone();
            let preserved_page = app.page;
            app.flow_set_zoom(app.zoom * 0.72, view, &ctx);
            assert_eq!(
                flow_ptr(&app),
                preserved_ptr,
                "{name}: zooming after typography reuses that layout"
            );
            assert_eq!(app.flow_state.as_ref().unwrap().cursor, preserved_cursor);
            assert_eq!(app.page, preserved_page);
            app.flow_set_zoom(custom_zoom, view, &ctx);
        }
        let final_ptr = flow_ptr(&app);
        let final_cursor = app.flow_state.as_ref().unwrap().cursor.clone();
        let final_page = app.page;
        app.flow_reset_default_zoom(view, &ctx);
        assert_eq!(flow_ptr(&app), final_ptr);
        assert_eq!(app.flow_state.as_ref().unwrap().cursor, final_cursor);
        assert_eq!(app.page, final_page);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn flow_all_column_counts_fit_zoom_freely_and_pan_within_bounds() {
        let ctx = egui::Context::default();
        for n in 1..=8usize {
            let mut app = flow_app(&format!("flow-columns-{n}"));
            let view = app.view_rect;
            app.set_flow_columns(n, &ctx);
            let (fit, fit_ptr, epoch, epoch_cursor, epoch_page) = {
                let st = app.flow_state.as_ref().unwrap();
                assert_eq!(st.layout.columns, n);
                assert_eq!(st.layout.rows, st.layout.column_count.div_ceil(n));
                assert!(
                    (app.zoom - st.fit_zoom).abs() < 1e-5,
                    "{n} columns start fitted"
                );
                (
                    st.fit_zoom,
                    flow_ptr(&app),
                    app.epoch,
                    st.cursor.clone(),
                    app.page,
                )
            };
            let (min_x, max_x, min_y, max_y) = flow_limits(&app, view);
            assert!(
                (max_x - min_x).abs() < 0.05,
                "{n}: fitted horizontal measure spans the viewport: {}",
                max_x - min_x
            );
            if n > 1 {
                assert!(
                    (max_y - min_y).abs() < 0.05,
                    "{n}: a fitted spread fits vertically: {}",
                    max_y - min_y
                );
            } else {
                assert!(
                    max_y - min_y > view.height(),
                    "single-column fitted Flow is a continuous vertical strip"
                );
            }
            let target = fit * 2.0;
            app.flow_set_zoom(target, view, &ctx);
            assert!(
                (app.zoom - target).abs() < 1e-4,
                "{n}: can magnify to 200% of fit"
            );
            if n == 8 {
                assert!(
                    app.zoom > fit * 1.99,
                    "eight columns must zoom in freely, not stay capped at the fitted scale"
                );
                assert!(
                    app.zoom > 1.4,
                    "eight-column camera zoom exceeds the old fit cap: {}",
                    app.zoom
                );
            }
            assert_eq!(flow_ptr(&app), fit_ptr, "{n}: zoom preserved layout");
            assert_eq!(app.epoch, epoch, "{n}: zoom preserved tile epoch");
            assert_eq!(app.flow_state.as_ref().unwrap().cursor, epoch_cursor);
            assert_eq!(app.page, epoch_page);
            let (min_x, max_x, min_y, max_y) = flow_limits(&app, view);
            assert!(
                max_x - min_x > 1.0 && max_y - min_y > 1.0,
                "{n}: 200% content overflows both axes"
            );
            // Negative content movement pulls the camera toward its maxima.
            let applied = app.flow_pan_by(-100_000.0, -100_000.0, view);
            assert!(
                applied.x < -100.0 && applied.y < -100.0,
                "{n}: drag translates across both axes"
            );
            let (active_row, rows) = {
                let st = app.flow_state.as_ref().unwrap();
                assert!(
                    (st.camera_x - max_x).abs() < 0.02 && (st.camera_y - max_y).abs() < 0.02,
                    "{n}: pan clamps at bottom-right padding"
                );
                (st.row, st.layout.rows.max(1))
            };
            assert_eq!(app.epoch, epoch);
            assert_eq!(flow_ptr(&app), fit_ptr);
            let beyond = app.flow_pan_by(-500.0, -500.0, view);
            assert!(
                beyond.x.abs() + beyond.y.abs() < 1e-4,
                "{n}: no overscroll past the clamp"
            );
            let panes = app.flow_visible_panes(view, 1.0);
            assert!(!panes.is_empty());
            for pane in &panes {
                let col = pane.page & !(FLOW_PAGE_BIT as usize);
                if n > 1 {
                    assert_eq!(col / n, active_row, "{n}: only the active spread is drawn");
                } else {
                    assert_eq!(col % 1, 0);
                }
                assert_eq!(pane.clip, view, "{n}: tile clip is the viewport");
                assert!(pane.screen.intersect(view).width() > 0.0);
            }
            if n > 1 {
                if rows > 1 {
                    assert!(app.flow_goto_row(1, view));
                    let home_ptr = flow_ptr(&app);
                    assert_eq!(home_ptr, fit_ptr, "turning spreads is not a reflow");
                    let st1 = app.flow_state.as_ref().unwrap();
                    assert_eq!(st1.row, 1);
                    let (_, _, home_min_y, _) = flow_limits(&app, view);
                    assert!(
                        (st1.camera_y - home_min_y).abs() < 0.02,
                        "{n}: magnified next spread starts at its top"
                    );
                    assert_eq!(st1.cursor.as_ref().unwrap().pos.column / n, 1);
                    app.flow_turn_spread(-1);
                    assert_eq!(app.flow_state.as_ref().unwrap().row, 0);
                }
            } else {
                let before_y = app.flow_state.as_ref().unwrap().camera_y;
                app.flow_scroll_by(-100_000.0);
                let st_top = app.flow_state.as_ref().unwrap();
                assert!(
                    st_top.camera_y < before_y,
                    "single Flow scrolls continuously back through its strip"
                );
                assert!((st_top.camera_y - min_y).abs() < 0.02);
            }
            // Reset is a fitted camera view of the still-identical layout.
            let ptr_before_reset = flow_ptr(&app);
            app.flow_reset_default_zoom(view, &ctx);
            assert_eq!(flow_ptr(&app), ptr_before_reset);
            assert_eq!(app.epoch, epoch);
            assert!((app.zoom - fit).abs() < 1e-5);
            let _ = std::fs::remove_dir_all(&app.data_dir);
        }
    }

    #[test]
    fn flow_multi_column_is_paged_and_turns_whole_screens() {
        let ctx = egui::Context::default();
        let mut app = flow_app("flow-paged");
        let view = app.view_rect;
        app.set_flow_columns(3, &ctx);
        let st = app.flow_state.as_ref().unwrap();
        assert_eq!(st.layout.columns, 3);
        assert!(st.layout.rows > 5);
        let rows = st.layout.rows;
        let fit_ptr = flow_ptr(&app);
        let fitted_limits = flow_limits(&app, view);
        assert!(
            (fitted_limits.1 - fitted_limits.0).abs() < 0.02
                && (fitted_limits.3 - fitted_limits.2).abs() < 0.02,
            "a fitted spread fills the viewport exactly within its camera limits"
        );
        // Move to a known middle screen by jumping to the middle of the book.
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
        let (row0, _, _) = app.flow_current_row().expect("current paged row");
        assert!(
            row0 > 0 && row0 + 1 < rows,
            "middle jump should land inside the book: row {row0}/{rows}"
        );
        let st = app.flow_state.as_ref().unwrap();
        let cursor0 = st.cursor.clone().expect("jump updates cursor");
        assert_eq!(
            cursor0.pos.column / 3,
            row0,
            "cursor belongs to the displayed spread"
        );
        assert_eq!(
            app.page,
            cursor0
                .pos
                .source_page
                .min(app.doc.as_ref().unwrap().page_count() - 1)
        );
        let (min_y, max_y) = (fitted_limits.2, fitted_limits.3);
        assert!(st.camera_y >= min_y - 0.02 && st.camera_y <= max_y + 0.02);
        // Next/previous are discrete whole-screen turns.
        app.turn(1);
        let (row1, _, _) = app.flow_current_row().unwrap();
        assert_eq!(
            row1,
            row0 + 1,
            "one next turns exactly one screenful of columns"
        );
        let st = app.flow_state.as_ref().unwrap();
        assert_eq!(st.row, row1);
        assert_eq!(st.cursor.as_ref().unwrap().pos.column / 3, row1);
        assert_eq!(app.page, st.cursor.as_ref().unwrap().pos.source_page);
        // Even a request for a small partial delta still turns a whole screen
        // in paged Flow rather than sliding the next row into view.
        app.flow_scroll_by(8.0);
        assert_eq!(app.flow_current_row().unwrap().0, row1 + 1);
        app.turn(-1);
        app.turn(-1);
        assert_eq!(app.flow_current_row().unwrap().0, row0);
        // At the top there is no previous screen; at the bottom no next screen.
        app.flow_jump_to_page(0);
        assert_eq!(app.flow_current_row().unwrap().0, 0);
        assert!(!app.can_turn(-1));
        assert!(app.can_turn(1));
        assert!(app.flow_goto_row(rows - 1, view));
        let last = app.flow_current_row().unwrap();
        assert_eq!(last.0, rows - 1);
        assert!(app.can_turn(-1));
        assert!(!app.can_turn(1));
        assert_eq!(flow_ptr(&app), fit_ptr, "paging never reflows the layout");

        // A single-column Flow stays continuous (not clipped to one screen row).
        app.set_flow_columns(1, &ctx);
        let st = app.flow_state.as_ref().unwrap();
        assert_eq!(st.layout.columns, 1);
        let (_, _, cmin, cmax) = flow_limits(&app, view);
        assert!(
            cmax - cmin > view.height(),
            "single-column Flow keeps continuous scrolling"
        );
        app.flow_jump_to_page(0);
        assert!(!app.can_turn(-1));
        app.turn(1);
        assert!(app.flow_state.as_ref().unwrap().camera_y > -FLOW_TOP_PAD - 0.01);
        assert!(app.can_turn(-1));
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn flow_magnified_paged_wheel_pans_inside_row_then_residual_turns() {
        let ctx = egui::Context::default();
        let mut app = flow_app("flow-wheel-zoom");
        let view = app.view_rect;
        app.set_flow_columns(3, &ctx);
        let fit = app.flow_state.as_ref().unwrap().fit_zoom;
        let rows = app.flow_state.as_ref().unwrap().layout.rows;
        assert!(rows > 2);
        // At fit, plain wheel retains its accumulated whole-spread paging.
        app.flow_paged_wheel(-(FLOW_WHEEL_TURN + 0.25), 0.0, false, view, 1.0);
        assert_eq!(
            app.flow_state.as_ref().unwrap().row,
            1,
            "fitted wheel turns a whole spread"
        );
        app.flow_jump_to_page(0);
        assert_eq!(app.flow_state.as_ref().unwrap().row, 0);
        app.flow_wheel_accum = 0.0;

        app.flow_set_zoom(fit * 2.5, view, &ctx);
        let st_ptr = flow_ptr(&app);
        let epoch = app.epoch;
        let (min_x, max_x, min_y, max_y) = flow_limits(&app, view);
        assert!(
            max_x - min_x > 100.0 && max_y - min_y > 100.0,
            "magnified spread overflows both axes"
        );
        let start_x = app.flow_state.as_ref().unwrap().camera_x;
        let start_y = app.flow_state.as_ref().unwrap().camera_y;
        // A small vertical notch pans down within the current spread, no turn.
        app.flow_paged_wheel(-20.0, 0.0, false, view, 1.0);
        let st = app.flow_state.as_ref().unwrap();
        assert_eq!(st.row, 0, "zoomed wheel must pan before turning");
        assert!(
            st.camera_y > start_y + 1.0,
            "wheel down advances inside the magnified spread"
        );
        assert_eq!(
            app.flow_wheel_accum, 0.0,
            "travel consumed by panning does not accumulate for a turn"
        );
        assert_eq!(flow_ptr(&app), st_ptr);
        assert_eq!(app.epoch, epoch);
        // Horizontal trackpad travel and Shift+wheel pan x without changing
        // row. Egui's raw wheel delta is the direction content should move,
        // so negative x moves the camera right toward later columns.
        app.flow_paged_wheel(0.0, -20.0, false, view, 1.0);
        let after_trackpad_x = app.flow_state.as_ref().unwrap().camera_x;
        assert!(
            after_trackpad_x > start_x + 1.0,
            "horizontal wheel delta pans the spread"
        );
        assert_eq!(app.flow_state.as_ref().unwrap().row, 0);
        app.flow_paged_wheel(-15.0, 0.0, true, view, 1.0);
        let after_shift_x = app.flow_state.as_ref().unwrap().camera_x;
        assert!(
            after_shift_x > after_trackpad_x + 1.0,
            "Shift+wheel pans horizontally"
        );
        assert_eq!(app.flow_state.as_ref().unwrap().row, 0);
        app.flow_wheel_accum = 0.0;
        // Exhaust downward travel; until the row actually turns, the active
        // spread stays row zero and its camera stays inside row-zero limits.
        let mut turned_at = None;
        for step in 0..400 {
            app.flow_paged_wheel(-20.0, 0.0, false, view, 1.0);
            let st = app.flow_state.as_ref().unwrap();
            if st.row != 0 {
                assert_eq!(
                    st.row, 1,
                    "one residual threshold moves exactly one spread forward"
                );
                turned_at = Some(step);
                break;
            }
            assert!(st.row == 0);
            assert!(st.camera_x >= min_x - 0.02 && st.camera_x <= max_x + 0.02);
            assert!(st.camera_y >= min_y - 0.02 && st.camera_y <= max_y + 0.02);
            for pane in app.flow_visible_panes(view, 1.0) {
                let col = pane.page & !(FLOW_PAGE_BIT as usize);
                assert_eq!(
                    col / 3,
                    0,
                    "panning the magnified spread never bleeds row 1 into view"
                );
                assert_eq!(pane.clip, view);
            }
        }
        assert!(
            turned_at.is_some(),
            "residual wheel travel reaches the next spread after panning to the bottom"
        );
        let st = app.flow_state.as_ref().unwrap();
        let (_, _, new_min_y, _) = flow_limits(&app, view);
        assert!(
            (st.camera_y - new_min_y).abs() < 0.02,
            "the next magnified spread starts at its top"
        );
        assert_eq!(st.cursor.as_ref().unwrap().pos.column / 3, 1);
        assert_eq!(
            flow_ptr(&app),
            st_ptr,
            "paged wheel panning/turning never reflows"
        );
        assert_eq!(app.epoch, epoch);
        for pane in app.flow_visible_panes(view, 1.0) {
            let col = pane.page & !(FLOW_PAGE_BIT as usize);
            assert_eq!(col / 3, 1, "after turning, only the new spread is drawable");
            assert_eq!(pane.clip, view);
        }
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn flow_columns_reflow_keeps_the_same_passage_on_the_current_screen() {
        let ctx = egui::Context::default();
        let mut app = flow_app("flow-cols");
        let view = app.view_rect;
        app.set_flow_columns(2, &ctx);
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 3);
        let old_layout = app.flow_state.as_ref().unwrap().layout.clone();
        let cursor = app
            .flow_state
            .as_ref()
            .unwrap()
            .cursor
            .clone()
            .expect("Flow cursor");
        let token = cursor.token.clone();
        let word = cursor.pos.word;
        let old_page = app.page;
        assert!(old_page > 1);
        app.set_flow_columns(4, &ctx);
        let st = app.flow_state.as_ref().unwrap();
        assert_eq!(st.layout.columns, 4);
        assert!(
            !Arc::ptr_eq(&st.layout, &old_layout),
            "changing columns is a real reflow"
        );
        let pos = st
            .layout
            .locate_word(word)
            .expect("passage survives column reflow");
        let located = st
            .layout
            .locate_anchor(&token)
            .expect("canonical Flow token relocates");
        let expected_row = pos.column / 4;
        let (actual_row, _, _) = app.flow_current_row().unwrap();
        assert_eq!(
            actual_row, expected_row,
            "the spread holding the passage is shown"
        );
        assert_eq!(actual_row, located.column / 4);
        assert_eq!(
            st.cursor.as_ref().map(|c| c.token.as_str()),
            Some(token.as_str())
        );
        assert_eq!(st.cursor.as_ref().map(|c| c.pos), Some(located));
        let (min_x, max_x, min_y, max_y) = flow_limits(&app, view);
        assert!(st.camera_x >= min_x - 0.02 && st.camera_x <= max_x + 0.02);
        assert!(st.camera_y >= min_y - 0.02 && st.camera_y <= max_y + 0.02);
        assert_eq!(
            app.page,
            pos.source_page
                .min(app.doc.as_ref().unwrap().page_count() - 1),
            "source page follows the passage"
        );
        assert!(
            app.page + 40 >= old_page,
            "reflow does not send the reader back to page one"
        );
        // Turning works from the reflowed columns and keeps the same layout.
        let before = app.flow_current_row().unwrap().0;
        let ptr_after = flow_ptr(&app);
        app.turn(1);
        assert_eq!(app.flow_current_row().unwrap().0, before + 1);
        app.turn(-1);
        assert_eq!(app.flow_current_row().unwrap().0, before);
        assert_eq!(flow_ptr(&app), ptr_after);

        // Flow is only offered to reflowable EPUBs.
        let mut pdf = app_with(Some(sample_path()), "flow-pdf");
        pdf.enter_flow(&ctx);
        assert!(!pdf.is_flow());
        let _ = std::fs::remove_dir_all(&app.data_dir);
        let _ = std::fs::remove_dir_all(&pdf.data_dir);
    }

    #[test]
    fn flow_typography_reflow_stays_on_the_same_passage_and_dispatches_new_layout() {
        let ctx = egui::Context::default();
        let mut app = flow_app("flow-typo");
        let view = app.view_rect;
        app.set_flow_columns(2, &ctx);
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 3);
        let token = app.current_epub_anchor().expect("Flow canonical anchor");
        let old_layout = app.flow_state.as_ref().unwrap().layout.clone();
        let old_columns = app.flow_state.as_ref().unwrap().layout.column_count;
        let old_page = app.page;
        let fit_before = app.flow_state.as_ref().unwrap().fit_zoom;
        app.settings.font.size = 40.0;
        app.settings.font.line_spacing = 1.8;
        app.apply_typography(&ctx);
        assert!(app.is_flow(), "typography changes keep Flow mode active");
        let st = app
            .flow_state
            .as_ref()
            .expect("new Flow layout is built immediately around the passage");
        assert!(
            !Arc::ptr_eq(&st.layout, &old_layout),
            "typography builds a new layout while the old one is alive"
        );
        assert_eq!(st.layout.columns, 2);
        assert!(
            st.layout.column_count > old_columns,
            "larger text needs more columns: {old_columns} -> {}",
            st.layout.column_count
        );
        assert!((app.epub_style.font_size - 40.0).abs() < 1e-6);
        assert!(app.doc.as_ref().unwrap().current_flow_layout().is_some());
        let pos = st
            .layout
            .locate_anchor(&token)
            .expect("same canonical passage resolves in the new style");
        assert_eq!(
            st.cursor.as_ref().map(|c| c.token.as_str()),
            Some(token.as_str())
        );
        assert_eq!(st.cursor.as_ref().map(|c| c.pos), Some(pos));
        assert_eq!(
            app.flow_current_row().unwrap().0,
            pos.column / 2,
            "new layout shows the screen holding the passage"
        );
        assert_eq!(
            app.page,
            pos.source_page
                .min(app.doc.as_ref().unwrap().page_count() - 1)
        );
        assert!(
            app.page + 40 >= old_page,
            "reading position stays in the same part of the book"
        );
        assert!(
            (app.zoom - st.fit_zoom).abs() < 1e-5,
            "non-custom zoom follows the new fitted baseline"
        );
        assert!(
            (st.fit_zoom - fit_before).abs() < 1e-4,
            "fit baseline depends on view/columns, not font size"
        );
        let (min_x, max_x, min_y, max_y) = flow_limits(&app, view);
        assert!(st.camera_x >= min_x - 0.02 && st.camera_x <= max_x + 0.02);
        assert!(st.camera_y >= min_y - 0.02 && st.camera_y <= max_y + 0.02);
        let typo_ptr = flow_ptr(&app);
        let typo_cursor = st.cursor.clone();
        let typo_page = app.page;
        app.flow_set_zoom(app.zoom * 1.6, view, &ctx);
        assert_eq!(flow_ptr(&app), typo_ptr);
        assert_eq!(app.flow_state.as_ref().unwrap().cursor, typo_cursor);
        assert_eq!(app.page, typo_page);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn flow_typography_follows_the_live_reading_focus_after_pointer_zoom() {
        for columns in [1usize, 3] {
            let ctx = egui::Context::default();
            let mut app = flow_app(&format!("flow-typo-live-focus-{columns}"));
            let view = app.view_rect;
            app.set_flow_columns(columns, &ctx);
            app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
            let fit = app.flow_state.as_ref().unwrap().fit_zoom;
            // A pointer-focal zoom (the Ctrl+wheel/pinch path) keeps the world
            // point under the pointer fixed but intentionally leaves the
            // logical cursor alone. The passage at the reading focus line is
            // now a different one than the stored cursor.
            let pointer = egui::pos2(view.center().x, view.min.y + 24.0);
            app.flow_zoom_at(fit * 2.5, Some(pointer), view, &ctx);
            let st = app.flow_state.as_ref().unwrap();
            let stored = st.cursor.clone().expect("stored cursor from the jump");
            let live = app
                .flow_cursor_from_view(st, view)
                .expect("live passage at the reading focus line");
            assert_ne!(stored.token, live.token, "{columns} columns: pointer-focal zoom moves a different passage under the reading focus line");
            let before_rect =
                flow_pos_rect(&app, view, live.pos).expect("live passage is on the active row");
            assert!(
                before_rect.intersect(view).width() > 1.0
                    && before_rect.intersect(view).height() > 1.0
            );
            let zoom_before = app.zoom;
            let epoch_before = app.epoch;
            let focus_y = view.min.y + view.height() * FLOW_ANCHOR_FRAC;

            // The anchor used by a typography change is the live focus passage.
            assert_eq!(
                app.current_epub_anchor().as_deref(),
                Some(live.token.as_str())
            );
            app.settings.font.family = "mono".into();
            app.apply_typography(&ctx);

            assert!(app.is_flow());
            assert!(app.epoch > epoch_before, "typography publishes fresh tiles");
            assert!(
                (app.zoom - zoom_before).abs() < 1e-4,
                "{columns} columns: custom physical zoom survives the font change"
            );
            assert!(app.flow_zoom_custom);
            let st = app.flow_state.as_ref().unwrap();
            let cursor = st
                .cursor
                .as_ref()
                .expect("font change relocated the live passage");
            assert_eq!(cursor.token, live.token, "{columns} columns: anchored token is the passage that was at the reading focus, not the stale pre-zoom cursor");
            assert_eq!(
                Some(cursor.pos),
                st.layout.locate_anchor(&live.token),
                "{columns} columns: cursor position matches the reflowed token"
            );
            assert_eq!(
                app.page,
                cursor
                    .pos
                    .source_page
                    .min(app.doc.as_ref().unwrap().page_count() - 1)
            );
            let after_rect = flow_pos_rect(&app, view, cursor.pos)
                .expect("anchored passage is on the active row after reflow");
            let visible = after_rect.intersect(view);
            assert!(
                visible.width() > 1.0 && visible.height() > 1.0,
                "{columns} columns: anchored passage remains visible: {after_rect:?} in {view:?}"
            );
            assert!(
                (after_rect.min.y - focus_y).abs() < 1.0,
                "{columns} columns: the anchored passage returns to the reading focus line ({focus_y}), got {}",
                after_rect.min.y
            );
            let _ = std::fs::remove_dir_all(&app.data_dir);
        }
    }

    #[test]
    fn changing_font_in_flow_ui_keeps_the_passage_at_the_reading_focus() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(book_path()), "flow-typo-live-ui");
        let mut t = 1.0;
        for _ in 0..5 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        // Enter Flow through the real toolbar button.
        let output = headless_frame_out(&ctx, &mut app, vec![], t);
        t += 0.05;
        let flow_pos = *text_centers(&output, "Flow").first().expect("Flow label");
        t = headless_click(&ctx, &mut app, flow_pos, t);
        for _ in 0..4 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        assert!(app.is_flow());
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
        headless_frame(&ctx, &mut app, vec![], t);
        t += 0.05;
        let view = app.view_rect;
        let fit = app.flow_state.as_ref().unwrap().fit_zoom;
        // Real Ctrl+wheel zoom at a pointer near the top of the page: this is
        // the pointer-focal zoom path that leaves the logical cursor behind.
        let pointer = egui::pos2(view.center().x, view.min.y + 24.0);
        headless_frame(&ctx, &mut app, vec![egui::Event::PointerMoved(pointer)], t);
        t += 0.05;
        let ctrl = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        headless_frame(
            &ctx,
            &mut app,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 420.0),
                modifiers: ctrl,
            }],
            t,
        );
        t += 0.05;
        // The zoom gesture settles over the following frames; let it finish so
        // the recorded zoom is the steady value before the font change.
        let mut settled_zoom = app.zoom;
        for _ in 0..20 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
            if (app.zoom - settled_zoom).abs() < 1e-6 {
                break;
            }
            settled_zoom = app.zoom;
        }
        let view = app.view_rect;
        let zoom_before = app.zoom;
        assert!(
            zoom_before > fit * 1.8,
            "real Ctrl+wheel magnified the camera: {zoom_before} vs fit {fit}"
        );
        assert!(app.flow_zoom_custom);
        let (stored_token, live_token, live_pos) = {
            let st = app.flow_state.as_ref().unwrap();
            let stored = st.cursor.clone().expect("cursor from the jump").token;
            let live = app
                .flow_cursor_from_view(st, view)
                .expect("passage at the reading focus line");
            (stored, live.token, live.pos)
        };
        assert_ne!(
            stored_token, live_token,
            "pointer-focal zoom moved the focus line to another passage"
        );
        let before_rect = flow_pos_rect(&app, view, live_pos)
            .expect("live passage visible before the font change");
        assert!(
            before_rect.intersect(view).width() > 1.0 && before_rect.intersect(view).height() > 1.0
        );
        let epoch_before = app.epoch;
        let focus_y = view.min.y + view.height() * FLOW_ANCHOR_FRAC;

        // Open the real Text settings popup, open its font-family combo and
        // choose the installed Monospace family with real pointer clicks.
        let output = headless_frame_out(&ctx, &mut app, vec![], t);
        t += 0.05;
        let text_btn = *text_centers(&output, "Text settings")
            .first()
            .expect("Text settings toolbar label");
        t = headless_click(&ctx, &mut app, text_btn, t);
        for _ in 0..5 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        assert!(app.show_text_settings, "Text settings popup is open");
        let output = headless_frame_out(&ctx, &mut app, vec![], t);
        t += 0.05;
        let combo = *text_centers(&output, "Serif").first().expect("font combo");
        t = headless_click(&ctx, &mut app, combo, t);
        for _ in 0..2 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        let output = headless_frame_out(&ctx, &mut app, vec![], t);
        t += 0.05;
        let mono = *text_centers(&output, "Monospace")
            .first()
            .expect("Monospace item");
        t = headless_click(&ctx, &mut app, mono, t);
        assert_eq!(
            app.settings.font.family, "mono",
            "clicking the real font item selects Monospace"
        );
        assert!(
            app.typography_dirty_since.is_some(),
            "font selection schedules the typography reflow"
        );
        assert!(
            app.flow_state.is_some(),
            "Flow stays active while the font change is pending"
        );
        // Let the 220 ms debounce fire on the next real UI frame without
        // sleeping the test: age only the pending timestamp.
        app.typography_dirty_since = Some(Instant::now() - Duration::from_millis(500));
        for _ in 0..4 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
            if app.typography_dirty_since.is_none() {
                break;
            }
        }
        assert!(
            app.typography_dirty_since.is_none(),
            "idle UI frame applied the typography"
        );
        assert_eq!(
            app.font_label, "Monospace",
            "the new family was resolved and applied"
        );
        assert!(app.epoch > epoch_before, "font change reflowed the EPUB");
        assert!(app.is_flow(), "Flow mode survived the font change");
        assert!(
            (app.zoom - zoom_before).abs() < 1e-4,
            "custom Flow zoom is preserved across the font change: {zoom_before} -> {}",
            app.zoom
        );
        assert!(app.flow_zoom_custom);
        let st = app.flow_state.as_ref().unwrap();
        let cursor = st.cursor.as_ref().expect("cursor after font change");
        assert_eq!(cursor.token, live_token, "font change anchors the passage that was at the reading focus line, not the stale pre-zoom cursor");
        assert_eq!(
            Some(cursor.pos),
            st.layout.locate_anchor(&live_token),
            "cursor position matches the reflowed canonical token"
        );
        assert_eq!(
            app.page,
            cursor
                .pos
                .source_page
                .min(app.doc.as_ref().unwrap().page_count() - 1)
        );
        let after_rect =
            flow_pos_rect(&app, view, cursor.pos).expect("anchored passage is on the active row");
        let visible = after_rect.intersect(view);
        assert!(
            visible.width() > 1.0 && visible.height() > 1.0,
            "anchored passage stays visible after the UI font change: {after_rect:?} in {view:?}"
        );
        assert!(
            (after_rect.min.y - focus_y).abs() < 1.0,
            "anchored passage sits at the reading focus line ({focus_y}), got {}",
            after_rect.min.y
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn optional_font_selection_in_flow_keeps_the_reading_focus_after_zoom() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(book_path()), "flow-optional-focus");
        let mut t = 1.0;
        for _ in 0..5 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        let output = headless_frame_out(&ctx, &mut app, vec![], t);
        t += 0.05;
        let flow_pos = *text_centers(&output, "Flow").first().expect("Flow label");
        t = headless_click(&ctx, &mut app, flow_pos, t);
        for _ in 0..4 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        assert!(app.is_flow());
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
        headless_frame(&ctx, &mut app, vec![], t);
        t += 0.05;
        let view = app.view_rect;
        let fit = app.flow_state.as_ref().unwrap().fit_zoom;
        let pointer = egui::pos2(view.center().x, view.min.y + 24.0);
        headless_frame(&ctx, &mut app, vec![egui::Event::PointerMoved(pointer)], t);
        t += 0.05;
        let ctrl = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        headless_frame(
            &ctx,
            &mut app,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 420.0),
                modifiers: ctrl,
            }],
            t,
        );
        t += 0.05;
        // Let egui's zoom gesture finish smoothing before recording zoom.
        let mut settled_zoom = app.zoom;
        for _ in 0..20 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
            if (app.zoom - settled_zoom).abs() < 1e-6 {
                break;
            }
            settled_zoom = app.zoom;
        }
        let view = app.view_rect;
        let zoom_before = app.zoom;
        assert!(zoom_before > fit * 1.8 && app.flow_zoom_custom);
        let (stored_token, live_token, live_pos) = {
            let st = app.flow_state.as_ref().unwrap();
            let stored = st.cursor.clone().expect("cursor from the jump").token;
            let live = app
                .flow_cursor_from_view(st, view)
                .expect("live reading focus passage");
            (stored, live.token, live.pos)
        };
        assert_ne!(stored_token, live_token);
        let before_rect = flow_pos_rect(&app, view, live_pos).unwrap();
        assert!(before_rect.intersect(view).height() > 1.0);
        let epoch_before = app.epoch;
        let focus_y = view.min.y + view.height() * FLOW_ANCHOR_FRAC;

        // Optional downloadable family selected through the real worker path,
        // with a local fixture transport (never the network).
        app.start_optional_font_download_with(
            "lora",
            true,
            OptionalFixtureTransport::new("lora", None, Duration::from_millis(5)),
            &ctx,
        );
        assert_eq!(app.pending_font_select.as_deref(), Some("lora"));
        let done = pump_optional_download(&ctx, &mut app, |app| {
            !app.font_downloads.is_active() && app.settings.font.family == "lora"
        });
        assert!(done, "fixture download completed and selected Lora");
        assert_eq!(app.font_label, "Lora");
        assert!(
            app.epoch > epoch_before,
            "selecting the downloaded font reflowed the EPUB"
        );
        assert!(
            app.is_flow(),
            "Flow stays active after the optional font is applied"
        );
        assert!(
            (app.zoom - zoom_before).abs() < 1e-4,
            "custom zoom survives the downloaded font selection: {zoom_before} -> {}",
            app.zoom
        );
        assert!(app.flow_zoom_custom);
        let st = app
            .flow_state
            .as_ref()
            .expect("Flow layout after optional font apply");
        let cursor = st
            .cursor
            .as_ref()
            .expect("cursor after optional font apply");
        assert_eq!(cursor.token, live_token, "downloaded font selection anchors the passage at the reading focus line, not the stale cursor");
        assert_eq!(Some(cursor.pos), st.layout.locate_anchor(&live_token));
        let after_rect =
            flow_pos_rect(&app, view, cursor.pos).expect("anchored passage on the active row");
        let visible = after_rect.intersect(view);
        assert!(
            visible.width() > 1.0 && visible.height() > 1.0,
            "passage remains visible after optional font selection"
        );
        assert!(
            (after_rect.min.y - focus_y).abs() < 1.0,
            "downloaded font selection returns the passage to the reading focus line ({focus_y}), got {}",
            after_rect.min.y
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn flow_viewport_resize_reflows_but_dpi_only_does_not_and_custom_zoom_survives() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = flow_app("flow-resize");
        let wide = app.view_rect;
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
        let token = app.current_epub_anchor().unwrap();
        let page = app.page;
        let old_layout = app.flow_state.as_ref().unwrap().layout.clone();
        let old_ptr = flow_ptr(&app);
        let old_epoch = app.epoch;
        let old_col_w = app.flow_state.as_ref().unwrap().layout.col_w;
        // Same logical viewport: no shape change, no reflow.
        app.flow_update(wide, &ctx, Instant::now());
        assert_eq!(flow_ptr(&app), old_ptr);
        assert_eq!(app.epoch, old_epoch);
        // Changing only device pixel ratio is not a layout input.
        ctx.set_pixels_per_point(1.5);
        app.flow_update(wide, &ctx, Instant::now());
        assert_eq!(
            flow_ptr(&app),
            old_ptr,
            "DPI-only change must not rebuild Flow geometry"
        );
        assert_eq!(app.epoch, old_epoch);
        // A custom camera choice survives an orientation/aspect change as the
        // same physical zoom; the layout still reflows to the new measure.
        app.flow_set_zoom(1.7, wide, &ctx);
        let custom_zoom = app.zoom;
        let portrait = egui::Rect::from_min_size(egui::pos2(40.0, 20.0), egui::vec2(760.0, 980.0));
        app.view_rect = portrait;
        app.flow_update(portrait, &ctx, Instant::now());
        let st = app.flow_state.as_ref().unwrap();
        assert!(
            !Arc::ptr_eq(&st.layout, &old_layout),
            "viewport/orientation change rebuilds the measure"
        );
        assert!(app.epoch > old_epoch);
        assert!(
            st.layout.col_w < old_col_w,
            "portrait measure is narrower: {} -> {}",
            old_col_w,
            st.layout.col_w
        );
        assert!(st.layout.column_count > 3);
        assert!(
            (app.zoom - custom_zoom).abs() < 1e-4,
            "custom physical zoom preserved across resize"
        );
        assert_eq!(
            st.cursor.as_ref().map(|c| c.token.as_str()),
            Some(token.as_str())
        );
        let pos = st.layout.locate_anchor(&token).unwrap();
        let shown =
            flow_pos_rect(&app, portrait, pos).expect("resized Flow shows the cursor's row");
        let visible = shown.intersect(portrait);
        assert!(
            visible.width() > 1.0 && visible.height() > 1.0,
            "relocated passage is visible after resize"
        );
        let (min_x, max_x, min_y, max_y) = flow_limits(&app, portrait);
        assert!(st.camera_x >= min_x - 0.02 && st.camera_x <= max_x + 0.02);
        assert!(st.camera_y >= min_y - 0.02 && st.camera_y <= max_y + 0.02);
        // Default (not custom) zoom follows the new layout's fit.
        app.flow_reset_default_zoom(portrait, &ctx);
        let fit_layout = app.flow_state.as_ref().unwrap().layout.clone();
        let fit = app.flow_state.as_ref().unwrap().fit_zoom;
        let landscape_small =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 620.0));
        app.view_rect = landscape_small;
        app.flow_update(landscape_small, &ctx, Instant::now());
        let st = app.flow_state.as_ref().unwrap();
        assert!(
            !Arc::ptr_eq(&st.layout, &fit_layout),
            "smaller landscape rebuilds the measure"
        );
        assert!(
            (app.zoom - st.fit_zoom).abs() < 1e-5,
            "default camera refits after reflow"
        );
        assert!((st.layout.col_w - (1000.0 - 2.0 * FLOW_SIDE_PAD) / st.fit_zoom).abs() < 0.05);
        let _ = (page, fit);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn flow_magnified_tiles_are_viewport_clipped_and_pixel_snapped() {
        let ctx = egui::Context::default();
        let mut app = flow_app("flow-tiles-crisp");
        let view = app.view_rect;
        app.set_flow_columns(3, &ctx);
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
        let fit = app.flow_state.as_ref().unwrap().fit_zoom;
        app.flow_set_zoom(fit * 3.2, view, &ctx);
        let doc = app.doc.clone().unwrap();
        let st = app.flow_state.as_ref().unwrap();
        let (col_w, col_h, cols, rows) = (
            st.layout.col_w,
            st.layout.col_h,
            st.layout.columns,
            st.layout.rows,
        );
        let active_row = st.row;
        let mut checked = 0usize;
        for ppp in [1.0f32, 1.25, 1.5, 2.0] {
            let panes = app.flow_visible_panes(view, ppp);
            assert!(!panes.is_empty());
            assert!(panes.len() <= cols);
            let q = tiles::quantize((app.zoom * ppp).max(1e-4));
            let dev = tiles::scale_of(q);
            let full_per_col = (col_w * dev / tiles::TILE_PX as f32).ceil().max(1.0) as usize
                * (col_h * dev / tiles::TILE_PX as f32).ceil().max(1.0) as usize;
            let mut visible_tiles = 0usize;
            for pane in &panes {
                assert_eq!(
                    pane.clip, view,
                    "Flow pane clip is the whole viewport, not the overflowing screen rect"
                );
                let col = pane.page & !(FLOW_PAGE_BIT as usize);
                assert!((pane.page & FLOW_PAGE_BIT as usize) != 0);
                assert_eq!(
                    col / cols,
                    active_row,
                    "only active-row virtual pages are in the draw list"
                );
                assert!(
                    pane.screen.intersect(view).width() > 0.0
                        && pane.screen.intersect(view).height() > 0.0
                );
                assert_eq!(
                    pane.screen.size(),
                    egui::vec2(col_w * app.zoom, col_h * app.zoom),
                    "destination size is the uniform camera scale"
                );
                // Only the origin is snapped to a physical pixel; width and
                // height stay the exact scaled layout size.
                assert!(
                    ((pane.screen.min.x * ppp).round() / ppp - pane.screen.min.x).abs() < 1e-3,
                    "ppp {ppp}: x origin on pixel grid"
                );
                assert!(
                    ((pane.screen.min.y * ppp).round() / ppp - pane.screen.min.y).abs() < 1e-3,
                    "ppp {ppp}: y origin on pixel grid"
                );
                let ts = app.visible_layer_tiles(&doc, pane, q, false);
                assert!(!ts.is_empty());
                visible_tiles += ts.len();
                for t in &ts {
                    assert!(
                        t.screen.intersect(view).width() > 0.0
                            && t.screen.intersect(view).height() > 0.0,
                        "ppp {ppp}: requested tile must intersect the viewport"
                    );
                    assert!(t.key.epoch == app.epoch && t.key.scale_q == q);
                }
            }
            assert!(visible_tiles > 0);
            assert!(visible_tiles < panes.len() * full_per_col,
                "ppp {ppp}: viewport clipping requests only a slice, got {visible_tiles} of {}*{full_per_col}", panes.len());
            checked += panes.len();
        }
        assert!(checked >= 4);
        assert!(rows > active_row);
        // Single-column continuous Flow likewise only emits rows intersecting
        // the viewport and keeps clip = view while magnified far beyond fit.
        app.set_flow_columns(1, &ctx);
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
        app.flow_set_zoom(app.flow_state.as_ref().unwrap().fit_zoom * 4.0, view, &ctx);
        let st = app.flow_state.as_ref().unwrap();
        let total_rows = st.layout.rows;
        let panes = app.flow_visible_panes(view, 1.25);
        assert!(
            !panes.is_empty() && panes.len() < total_rows,
            "single Flow walks only visible rows: {} of {total_rows}",
            panes.len()
        );
        for pane in &panes {
            assert_eq!(pane.clip, view);
            assert!(pane.screen.intersect(view).height() > 0.0);
            assert!(((pane.screen.min.y * 1.25).round() / 1.25 - pane.screen.min.y).abs() < 1e-3);
        }
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn flow_zoom_preserves_bookmarks_search_and_canonical_jumps() {
        let ctx = egui::Context::default();
        let mut app = flow_app("flow-mapping");
        let view = app.view_rect;
        app.set_flow_columns(2, &ctx);
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
        let token = app.current_epub_anchor().expect("Flow canonical anchor");
        let mark_ctx = app.current_mark_context();
        assert_eq!(
            mark_ctx.anchor.as_deref(),
            Some(token.as_str()),
            "note/bookmark context stores the cursor token"
        );
        let saved_cursor = app.flow_state.as_ref().unwrap().cursor.clone().unwrap();
        let saved_page = app.page;
        let saved_ptr = flow_ptr(&app);
        let fit = app.flow_state.as_ref().unwrap().fit_zoom;
        app.flow_set_zoom(fit * 2.4, view, &ctx);
        app.flow_pan_by(-37.0, -91.0, view);
        // The zoom itself never replaced the cursor/page; the deliberate
        // reading-movement pan above is allowed to update them.
        let epoch = app.epoch;
        let moved_cursor = app.flow_state.as_ref().unwrap().cursor.clone().unwrap();
        let moved_page = app.page;
        assert_eq!(flow_ptr(&app), saved_ptr);
        assert_eq!(epoch, app.epoch);
        // Even after camera panning, the saved canonical token resolves and a
        // note/bookmark jump relocates it at the current zoom without reflow.
        app.flow_jump_to_page(0);
        assert_ne!(app.current_epub_anchor().as_deref(), Some(token.as_str()));
        assert!(app.navigate_to_anchor(&token, None, &ctx));
        let st = app.flow_state.as_ref().unwrap();
        let pos = st.layout.locate_anchor(&token).unwrap();
        assert_eq!(
            flow_ptr(&app),
            saved_ptr,
            "anchor navigation at zoom does not rebuild"
        );
        assert_eq!(app.epoch, epoch);
        assert!(st
            .cursor
            .as_ref()
            .is_some_and(|c| c.token == token && c.pos == pos));
        assert_eq!(st.row, pos.column / 2);
        assert_eq!(
            app.page,
            pos.source_page
                .min(app.doc.as_ref().unwrap().page_count() - 1)
        );
        let target_rect = flow_pos_rect(&app, view, pos).expect("anchor target is on active row");
        assert!(
            target_rect.intersect(view).width() > 1.0 && target_rect.intersect(view).height() > 1.0,
            "anchor target is visible at custom zoom"
        );
        assert!(
            (app.zoom - fit * 2.4).abs() < 1e-4,
            "navigation keeps the reader's zoom"
        );

        // Search jumps map a fixed source page through FlowLayout::locate_page
        // to the right spread/column and respect the same zoom/camera.
        let hits = app.doc.as_ref().unwrap().search("the");
        assert!(!hits.is_empty(), "fixture has searchable text");
        let hit = hits.iter().find(|h| h.page > 0).unwrap_or(&hits[0]);
        let hit_page = hit.page.min(app.doc.as_ref().unwrap().page_count() - 1);
        app.flow_jump_to_page(hit_page);
        let st = app.flow_state.as_ref().unwrap();
        let mapped = st
            .layout
            .locate_page(hit_page)
            .expect("search page has a Flow block");
        let cur = st
            .cursor
            .as_ref()
            .expect("search jump sets semantic cursor");
        assert_eq!(cur.pos, mapped);
        assert_eq!(st.row, mapped.column / 2);
        assert_eq!(
            app.page,
            mapped
                .source_page
                .min(app.doc.as_ref().unwrap().page_count() - 1)
        );
        let hit_rect = flow_pos_rect(&app, view, mapped).unwrap();
        assert!(
            hit_rect.intersect(view).width() > 1.0 && hit_rect.intersect(view).height() > 1.0,
            "search target visible after magnified jump"
        );
        // Current source page is always the cursor's mapped page after a
        // reading movement, never an artifact of camera zoom.
        let expected = cur
            .pos
            .source_page
            .min(app.doc.as_ref().unwrap().page_count() - 1);
        assert_eq!(app.page, expected);
        let _ = (saved_cursor, saved_page, moved_cursor, moved_page);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn flow_real_wheel_and_drag_input_zoom_pages_pans_both_axes_without_reflow() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = flow_app("flow-real-input");
        let view = app.view_rect;
        app.set_flow_columns(3, &ctx);
        let fit = app.flow_state.as_ref().unwrap().fit_zoom;
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
        app.flow_set_zoom(fit * 2.5, view, &ctx);
        let ptr = flow_ptr(&app);
        let epoch = app.epoch;
        let cursor = app.flow_state.as_ref().unwrap().cursor.clone();
        let page = app.page;
        let row = app.flow_state.as_ref().unwrap().row;
        let center = view.center();
        flow_input_frame(
            &ctx,
            &mut app,
            view,
            vec![egui::Event::PointerMoved(center)],
            1.0,
        );
        flow_input_frame(&ctx, &mut app, view, vec![], 1.05);

        // A real plain wheel event pans down within the magnified spread.
        let cam_y = app.flow_state.as_ref().unwrap().camera_y;
        flow_input_frame(
            &ctx,
            &mut app,
            view,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -20.0),
                modifiers: egui::Modifiers::default(),
            }],
            1.10,
        );
        let st = app.flow_state.as_ref().unwrap();
        assert_eq!(st.row, row);
        assert!(
            st.camera_y > cam_y + 1.0,
            "real wheel down pans within the active spread"
        );
        assert_eq!(app.flow_wheel_accum, 0.0);
        assert_eq!(flow_ptr(&app), ptr);
        assert_eq!(app.epoch, epoch);
        // The wheel was reading movement, so the page tracking the visible
        // line may update; pure zoom below must then freeze the new cursor.
        let cursor_after_wheel = app.flow_state.as_ref().unwrap().cursor.clone();
        let page_after_wheel = app.page;
        let zoom_before = app.zoom;
        let ctrl = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        flow_input_frame(
            &ctx,
            &mut app,
            view,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 18.0),
                modifiers: ctrl,
            }],
            1.15,
        );
        assert!(
            app.zoom > zoom_before,
            "real Ctrl+wheel magnifies the camera"
        );
        assert_eq!(flow_ptr(&app), ptr, "Ctrl+wheel never reflows");
        assert_eq!(app.epoch, epoch);
        assert_eq!(app.flow_state.as_ref().unwrap().cursor, cursor_after_wheel);
        assert_eq!(app.page, page_after_wheel);
        assert_eq!(app.flow_state.as_ref().unwrap().row, row);
        assert_ne!(Some(app.zoom), Some(zoom_before));

        // Shift+wheel arrives as horizontal raw scrolling in egui.
        let cam_x = app.flow_state.as_ref().unwrap().camera_x;
        let shift = egui::Modifiers {
            shift: true,
            ..Default::default()
        };
        flow_input_frame(
            &ctx,
            &mut app,
            view,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -24.0),
                modifiers: shift,
            }],
            1.20,
        );
        let st = app.flow_state.as_ref().unwrap();
        assert!(
            st.camera_x > cam_x + 1.0,
            "real Shift+wheel pans horizontally"
        );
        assert_eq!(st.row, row);
        assert_eq!(flow_ptr(&app), ptr);
        assert_eq!(app.epoch, epoch);

        // Real pointer drag pans both axes (and stops at camera bounds).
        let before_drag = {
            let st = app.flow_state.as_ref().unwrap();
            (st.camera_x, st.camera_y)
        };
        let down = egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        };
        let moved = egui::Event::PointerMoved(center + egui::vec2(-28.0, -32.0));
        let up = egui::Event::PointerButton {
            pos: center + egui::vec2(-28.0, -32.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        };
        flow_input_frame(
            &ctx,
            &mut app,
            view,
            vec![egui::Event::PointerMoved(center)],
            1.25,
        );
        flow_input_frame(&ctx, &mut app, view, vec![down], 1.30);
        flow_input_frame(&ctx, &mut app, view, vec![moved], 1.33);
        flow_input_frame(&ctx, &mut app, view, vec![], 1.36);
        let st = app.flow_state.as_ref().unwrap();
        assert!(st.camera_x > before_drag.0 + 1.0 && st.camera_y > before_drag.1 + 1.0,
            "dragging up-left moves the camera down-right on both axes: {before_drag:?} -> ({}, {})", st.camera_x, st.camera_y);
        assert_eq!(st.row, row, "paged drag is confined to the active spread");
        assert_eq!(flow_ptr(&app), ptr);
        assert_eq!(app.epoch, epoch);
        flow_input_frame(&ctx, &mut app, view, vec![up], 1.40);
        let _ = (cursor, page);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    fn flow_input_frame(
        ctx: &egui::Context,
        app: &mut Ketab,
        view: egui::Rect,
        events: Vec<egui::Event>,
        time: f64,
    ) {
        let raw = egui::RawInput {
            screen_rect: Some(view),
            time: Some(time),
            events,
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    let response = ui.interact(
                        view,
                        egui::Id::new("flow-real-input-view"),
                        egui::Sense::click_and_drag(),
                    );
                    app.flow_input(&response, view, ctx);
                });
        });
    }

    fn headless_frame(ctx: &egui::Context, app: &mut Ketab, events: Vec<egui::Event>, time: f64) {
        let _ = headless_frame_out(ctx, app, events, time);
    }

    fn headless_frame_out(
        ctx: &egui::Context,
        app: &mut Ketab,
        events: Vec<egui::Event>,
        time: f64,
    ) -> egui::FullOutput {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1440.0, 803.0),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        ctx.run(raw, |ctx| app.ui_frame(ctx))
    }

    fn headless_frame_in(
        ctx: &egui::Context,
        app: &mut Ketab,
        screen: egui::Rect,
        events: Vec<egui::Event>,
        time: f64,
    ) -> egui::FullOutput {
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(time),
            events,
            ..Default::default()
        };
        ctx.run(raw, |ctx| app.ui_frame(ctx))
    }

    #[test]
    fn open_browser_geometry_is_compact_and_always_fits_the_window() {
        let normal = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1150.0, 820.0));
        let compact = open_dialog_size(normal);
        assert_eq!(
            compact,
            egui::vec2(528.0, 424.0),
            "browser opens as a compact centred dialog"
        );
        assert!(compact.x < normal.width() * 0.5 && compact.y < normal.height() * 0.6);
        // It shrinks on the app's minimum-size window instead of running off-screen.
        let tiny = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(420.0, 420.0));
        let small = open_dialog_size(tiny);
        assert!(small.x < compact.x && small.y < compact.y);
        assert!(
            small.x + 24.0 <= tiny.width(),
            "inner width plus window frame must fit: {small:?}"
        );
        assert!(
            small.y + 52.0 <= tiny.height(),
            "inner height plus title bar/frame must fit: {small:?}"
        );

        for (tag, screen) in [("open-size-normal", normal), ("open-size-tiny", tiny)] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(1.0);
            let mut app = app_with(Some(book_path()), tag);
            // A long current-directory path must not widen the dialog.
            app.browser.path_text = "C:\\Users\\Reader\\Documents\\A very long library folder with many chapters and editions\\Books".to_string();
            app.show_browser = true;
            let mut rect = None;
            for i in 0..5 {
                let _ = headless_frame_in(&ctx, &mut app, screen, vec![], 1.0 + i as f64 * 0.05);
                rect = ctx.memory(|m| m.area_rect(egui::Id::new("Open a book")));
            }
            let rect = rect.expect("Open dialog must be laid out");
            assert!(
                rect.width() <= compact.x + 20.0,
                "{tag}: dialog stretched to width {} on {screen:?}",
                rect.width()
            );
            assert!(
                rect.left() >= screen.left() && rect.right() <= screen.right(),
                "{tag}: dialog {rect:?} leaves the window horizontally"
            );
            assert!(
                rect.top() >= screen.top() && rect.bottom() <= screen.bottom(),
                "{tag}: dialog {rect:?} leaves the window vertically"
            );
            let _ = std::fs::remove_dir_all(&app.data_dir);
        }
    }

    #[test]
    fn open_browser_close_button_is_visible_and_closes_the_dialog() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 680.0));
        let mut app = app_with(Some(book_path()), "open-close");
        app.show_browser = true;
        let mut t = 1.0;
        for _ in 0..4 {
            let _ = headless_frame_in(&ctx, &mut app, screen, vec![], t);
            t += 0.05;
        }
        let rect = ctx
            .memory(|m| m.area_rect(egui::Id::new("Open a book")))
            .expect("Open dialog rect");
        // egui paints the title-bar close X at the top-right of the window.
        let close = egui::pos2(rect.right() - 12.0, rect.top() + 18.0);
        assert!(
            screen.contains(close),
            "Close button must be on-screen: {close:?} in {screen:?}"
        );
        let press = |pressed| egui::Event::PointerButton {
            pos: close,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let _ = headless_frame_in(
            &ctx,
            &mut app,
            screen,
            vec![egui::Event::PointerMoved(close)],
            t,
        );
        t += 0.04;
        let _ = headless_frame_in(&ctx, &mut app, screen, vec![press(true)], t);
        t += 0.04;
        let _ = headless_frame_in(&ctx, &mut app, screen, vec![press(false)], t);
        t += 0.08;
        let _ = headless_frame_in(&ctx, &mut app, screen, vec![], t);
        assert!(
            !app.show_browser,
            "clicking the visible title-bar X must close the compact browser"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn dimmer_is_one_topmost_layer_over_the_whole_window() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 800.0));
        let mut app = app_with(Some(book_path()), "dim-whole-window");
        // Warm up the title bar, toolbar, status bar and reader.
        let _ = headless_frame_in(&ctx, &mut app, screen, vec![], 1.0);
        app.settings.dim_percent = 50;
        let dim = egui::Color32::from_black_alpha((0.50_f32 * 255.0).round() as u8);
        let output = headless_frame_in(&ctx, &mut app, screen, vec![], 1.1);

        let rects: Vec<(usize, egui::Rect, egui::Color32)> = output
            .shapes
            .iter()
            .enumerate()
            .filter_map(|(i, clipped)| match &clipped.shape {
                egui::Shape::Rect(r) => Some((i, r.rect, r.fill)),
                _ => None,
            })
            .collect();
        let dimmer = rects
            .iter()
            .find(|(_, rect, fill)| *rect == screen && *fill == dim)
            .expect("full-window dimmer rectangle must be painted");
        assert_eq!(dimmer.0, output.shapes.len() - 1, "the dimmer must be the topmost painted shape, above title bar, toolbar, sidebars, page overlays and popups");
        // Chrome is actually painted underneath it, not skipped.
        assert!(
            rects.iter().any(|(i, rect, _)| *i < dimmer.0
                && rect.width() == screen.width()
                && rect.height() < 120.0),
            "title bar/toolbar panels should sit below the dimmer"
        );

        // 0% is completely transparent: no dim rectangle is emitted.
        app.settings.dim_percent = 0;
        let clear = headless_frame_in(&ctx, &mut app, screen, vec![], 1.2);
        assert!(!clear.shapes.iter().any(|clipped| matches!(&clipped.shape, egui::Shape::Rect(r) if r.rect == screen && r.fill.a() > 0 && r.fill.r() == 0 && r.fill.g() == 0 && r.fill.b() == 0)), "0% dimmer must paint nothing");

        // 75% is the stored maximum and still covers every pixel exactly once.
        app.settings.dim_percent = 250;
        app.settings.sanitize();
        let max_dim = egui::Color32::from_black_alpha((0.75_f32 * 255.0).round() as u8);
        let strongest = headless_frame_in(&ctx, &mut app, screen, vec![], 1.3);
        assert!(strongest.shapes.iter().any(|clipped| matches!(&clipped.shape, egui::Shape::Rect(r) if r.rect == screen && r.fill == max_dim)), "maximum dimmer covers the complete window");
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn titlebar_and_toolbar_have_no_full_width_separator_rules() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 800.0));
        let mut app = app_with(Some(book_path()), "seamless-top-chrome");
        let _ = headless_frame_in(&ctx, &mut app, screen, vec![], 1.0);
        let output = headless_frame_in(&ctx, &mut app, screen, vec![], 1.1);
        fn collect(shape: &egui::Shape, out: &mut Vec<([egui::Pos2; 2], egui::Stroke)>) {
            match shape {
                egui::Shape::LineSegment { points, stroke } => out.push((*points, *stroke)),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        let mut lines = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut lines);
        }
        for (points, stroke) in lines {
            let dx = (points[1].x - points[0].x).abs();
            let dy = (points[1].y - points[0].y).abs();
            let near_top =
                points[0].y.min(points[1].y) <= crate::title_bar::TITLE_BAR_HEIGHT + 130.0;
            assert!(
                !(near_top
                    && dy < 0.05
                    && dx >= screen.width() * 0.8
                    && stroke.width > 0.0
                    && stroke.color.a() > 0),
                "visible full-width rule at the title bar/toolbar boundary: {points:?} {stroke:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    fn find_text_center(shape: &egui::Shape, wanted: &str, out: &mut Vec<egui::Pos2>) {
        match shape {
            egui::Shape::Text(text) => {
                if text.galley.text() == wanted {
                    let r = egui::Rect::from_min_size(text.pos, text.galley.size());
                    out.push(r.center());
                }
            }
            egui::Shape::Vec(shapes) => {
                for s in shapes {
                    find_text_center(s, wanted, out);
                }
            }
            _ => {}
        }
    }

    fn text_centers(output: &egui::FullOutput, wanted: &str) -> Vec<egui::Pos2> {
        let mut out = Vec::new();
        for clipped in &output.shapes {
            find_text_center(&clipped.shape, wanted, &mut out);
        }
        out
    }

    fn headless_click(ctx: &egui::Context, app: &mut Ketab, pos: egui::Pos2, time: f64) -> f64 {
        let press = egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        };
        let release = egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        };
        headless_frame(ctx, app, vec![egui::Event::PointerMoved(pos)], time);
        headless_frame(ctx, app, vec![press], time + 0.03);
        headless_frame(ctx, app, vec![release], time + 0.06);
        headless_frame(ctx, app, vec![], time + 0.12);
        time + 0.18
    }

    /// Paint rectangles for every text galley equal to `wanted`.
    fn painted_text_rects(output: &egui::FullOutput, wanted: &str) -> Vec<egui::Rect> {
        fn walk(shape: &egui::Shape, wanted: &str, out: &mut Vec<egui::Rect>) {
            match shape {
                egui::Shape::Text(text) => {
                    if text.galley.text() == wanted {
                        out.push(egui::Rect::from_min_size(text.pos, text.galley.size()));
                    }
                }
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, wanted, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &output.shapes {
            walk(&clipped.shape, wanted, &mut out);
        }
        out
    }

    /// Small rounded-rect backgrounds painted by the real toolbar buttons.
    fn painted_rects(output: &egui::FullOutput) -> Vec<egui::Rect> {
        fn walk(shape: &egui::Shape, out: &mut Vec<egui::Rect>) {
            match shape {
                egui::Shape::Rect(rect) => out.push(rect.rect),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &output.shapes {
            walk(&clipped.shape, &mut out);
        }
        out
    }

    /// Centres of the real top-bar Previous/Next pill buttons in Flow, found
    /// from the painted 30x30 button backgrounds flanking the "/ N" label.
    fn flow_toolbar_turn_buttons(
        output: &egui::FullOutput,
        page_count: usize,
    ) -> (egui::Pos2, egui::Pos2) {
        let label = format!("/ {page_count}");
        let page_label = painted_text_rects(output, &label)
            .into_iter()
            .next()
            .expect("page count label is painted");
        let row_y = page_label.center().y;
        let mut pills: Vec<egui::Rect> = painted_rects(output)
            .into_iter()
            .filter(|r| {
                (r.width() - 30.0).abs() < 1.0
                    && (r.height() - 30.0).abs() < 1.0
                    && (r.center().y - row_y).abs() < 3.0
            })
            .collect();
        pills.sort_by(|a, b| a.min.x.partial_cmp(&b.min.x).unwrap());
        pills.dedup_by(|a, b| (a.min.x - b.min.x).abs() < 0.5 && (a.min.y - b.min.y).abs() < 0.5);
        let prev = pills
            .iter()
            .filter(|r| r.max.x < page_label.min.x)
            .max_by(|a, b| a.max.x.partial_cmp(&b.max.x).unwrap())
            .expect("Previous button left of the page counter")
            .center();
        let next = pills
            .iter()
            .filter(|r| r.min.x > page_label.max.x)
            .min_by(|a, b| a.min.x.partial_cmp(&b.min.x).unwrap())
            .expect("Next button right of the page counter")
            .center();
        (prev, next)
    }

    #[test]
    fn flow_next_and_prev_clicks_never_trigger_viewer_double_click_zoom() {
        for columns in [1usize, 3] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(1.0);
            let mut app = app_with(Some(book_path()), &format!("flow-nav-double-{columns}"));
            app.settings.flow_columns = columns;
            let mut t = 1.0;
            for _ in 0..5 {
                headless_frame(&ctx, &mut app, vec![], t);
                t += 0.05;
            }
            // Enter Flow through the real toolbar button.
            let output = headless_frame_out(&ctx, &mut app, vec![], t);
            t += 0.05;
            let flow_pos = *text_centers(&output, "Flow")
                .first()
                .expect("Flow toolbar label");
            t = headless_click(&ctx, &mut app, flow_pos, t);
            for _ in 0..4 {
                headless_frame(&ctx, &mut app, vec![], t);
                t += 0.05;
            }
            assert!(
                app.is_flow() && app.flow_state.is_some(),
                "Flow mode entered through the real UI"
            );

            // Start mid-book with a custom camera zoom so any reset is visible.
            app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
            let view = app.view_rect;
            let fit = app.flow_state.as_ref().unwrap().fit_zoom;
            app.flow_set_zoom(fit * 1.8, view, &ctx);
            let zoom = app.zoom;
            assert!((zoom - fit * 1.8).abs() < 1e-4);
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;

            let (left_edge, right_edge) = controls::nav_button_rects(view);
            let edge_prev = left_edge.center();
            let edge_next = right_edge.center();
            let camera_y = |app: &Ketab| app.flow_state.as_ref().unwrap().camera_y;
            let row = |app: &Ketab| app.flow_state.as_ref().unwrap().row;

            // Pause long enough that the previous click cannot be counted as
            // part of a double-/triple-click on the next target.
            let pause = |app: &mut Ketab, t: &mut f64| {
                for _ in 0..22 {
                    headless_frame(&ctx, app, vec![], *t);
                    *t += 0.05;
                }
            };

            pause(&mut app, &mut t);
            let output = headless_frame_out(&ctx, &mut app, vec![], t);
            t += 0.05;
            let (top_prev, top_next) =
                flow_toolbar_turn_buttons(&output, app.doc.as_ref().unwrap().page_count());

            // 1) Top-bar Next clicked twice with real pointer events.
            let before_row = row(&app);
            let before_y = camera_y(&app);
            t = headless_click(&ctx, &mut app, top_next, t);
            let mid_row = row(&app);
            let mid_y = camera_y(&app);
            t = headless_click(&ctx, &mut app, top_next, t);
            assert!(
                (app.zoom - zoom).abs() < 1e-5,
                "{columns} columns: top-bar Next double-click must not reset zoom ({zoom} -> {})",
                app.zoom
            );
            if columns > 1 {
                assert_eq!(
                    mid_row,
                    before_row + 1,
                    "{columns} columns: first top-bar Next turns one spread"
                );
                assert_eq!(
                    row(&app),
                    before_row + 2,
                    "{columns} columns: second top-bar Next turns one more spread"
                );
            } else {
                assert!(
                    mid_y > before_y + 1.0,
                    "first top-bar Next scrolls single-column Flow forward"
                );
                assert!(
                    camera_y(&app) > mid_y + 1.0,
                    "second top-bar Next scrolls single-column Flow forward again"
                );
            }

            // 2) Top-bar Prev clicked twice.
            pause(&mut app, &mut t);
            let before_row = row(&app);
            let before_y = camera_y(&app);
            t = headless_click(&ctx, &mut app, top_prev, t);
            let mid_row = row(&app);
            let mid_y = camera_y(&app);
            t = headless_click(&ctx, &mut app, top_prev, t);
            assert!(
                (app.zoom - zoom).abs() < 1e-5,
                "{columns} columns: top-bar Prev double-click must not reset zoom ({zoom} -> {})",
                app.zoom
            );
            if columns > 1 {
                assert_eq!(
                    mid_row,
                    before_row - 1,
                    "{columns} columns: first top-bar Prev turns back one spread"
                );
                assert_eq!(
                    row(&app),
                    before_row - 2,
                    "{columns} columns: second top-bar Prev turns back one more spread"
                );
            } else {
                assert!(
                    mid_y < before_y - 1.0,
                    "first top-bar Prev scrolls single-column Flow back"
                );
                assert!(
                    camera_y(&app) < mid_y - 1.0,
                    "second top-bar Prev scrolls single-column Flow back again"
                );
            }

            // 3) In-viewer edge Next clicked twice. These painted turners live
            // inside the viewer's own Response, which is exactly the trap.
            pause(&mut app, &mut t);
            let before_row = row(&app);
            let before_y = camera_y(&app);
            t = headless_click(&ctx, &mut app, edge_next, t);
            let mid_row = row(&app);
            let mid_y = camera_y(&app);
            t = headless_click(&ctx, &mut app, edge_next, t);
            assert!(
                (app.zoom - zoom).abs() < 1e-4,
                "{columns} columns: double-clicking edge Next must not zoom/reset ({zoom} -> {})",
                app.zoom
            );
            assert!(
                app.flow_zoom_custom,
                "{columns} columns: custom zoom stays active after edge Next double-click"
            );
            if columns > 1 {
                assert_eq!(
                    mid_row,
                    before_row + 1,
                    "{columns} columns: first edge Next turns one spread"
                );
                assert_eq!(
                    row(&app),
                    before_row + 2,
                    "{columns} columns: second edge Next turns one more spread instead of zooming"
                );
            } else {
                assert!(
                    mid_y > before_y + 1.0,
                    "first edge Next scrolls single-column Flow forward"
                );
                assert!(
                    camera_y(&app) > mid_y + 1.0,
                    "second edge Next scrolls single-column Flow forward instead of zooming"
                );
            }

            // 4) In-viewer edge Prev clicked twice.
            pause(&mut app, &mut t);
            let before_row = row(&app);
            let before_y = camera_y(&app);
            t = headless_click(&ctx, &mut app, edge_prev, t);
            let mid_row = row(&app);
            let mid_y = camera_y(&app);
            t = headless_click(&ctx, &mut app, edge_prev, t);
            assert!(
                (app.zoom - zoom).abs() < 1e-4,
                "{columns} columns: double-clicking edge Prev must not zoom/reset ({zoom} -> {})",
                app.zoom
            );
            assert!(
                app.flow_zoom_custom,
                "{columns} columns: custom zoom stays active after edge Prev double-click"
            );
            if columns > 1 {
                assert_eq!(
                    mid_row,
                    before_row - 1,
                    "{columns} columns: first edge Prev turns back one spread"
                );
                assert_eq!(row(&app), before_row - 2, "{columns} columns: second edge Prev turns back one more spread instead of zooming");
            } else {
                assert!(
                    mid_y < before_y - 1.0,
                    "first edge Prev scrolls single-column Flow back"
                );
                assert!(
                    camera_y(&app) < mid_y - 1.0,
                    "second edge Prev scrolls single-column Flow back instead of zooming"
                );
            }

            // 5) A genuine double-click on the reading surface still resets to fit.
            pause(&mut app, &mut t);
            assert!(
                (app.zoom - zoom).abs() < 1e-4,
                "buttons left the custom zoom intact before the surface test"
            );
            t = headless_click(&ctx, &mut app, view.center(), t);
            let _ = headless_click(&ctx, &mut app, view.center(), t);
            assert!((app.zoom - fit).abs() < 1e-5, "{columns} columns: genuine surface double-click resets zoom to fit (got {} expected {fit})", app.zoom);
            assert!(
                !app.flow_zoom_custom,
                "{columns} columns: surface double-click returns to fitted Flow"
            );
            let _ = std::fs::remove_dir_all(&app.data_dir);
        }
    }

    #[test]
    fn real_toolbar_flow_text_and_collapse_controls_work_with_pointer_and_escape() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(book_path()), "headless-ui");
        let mut t = 1.0;
        // Settle the toolbar's measured capsule layout.
        let mut output = None;
        for _ in 0..4 {
            output = Some(headless_frame_out(&ctx, &mut app, vec![], t));
            t += 0.05;
        }
        let output = output.unwrap();
        let flow_centers = text_centers(&output, "Flow");
        let text_centers_v = text_centers(&output, "Text settings");
        let settings_centers = text_centers(&output, "Settings");
        // Click Flow in the second row.
        let flow_pos = *flow_centers.first().expect("Flow label must be rendered");
        t = headless_click(&ctx, &mut app, flow_pos, t);
        assert!(
            app.is_flow(),
            "clicking the real Flow button must enter Flow mode"
        );
        assert!(app.flow_state.is_some());
        headless_frame(&ctx, &mut app, vec![], t);
        t += 0.05;

        // Click the dedicated Text settings button in the pinned top-right cluster.
        let text_pos = *text_centers_v.first().expect("Text label must be rendered");
        t = headless_click(&ctx, &mut app, text_pos, t);
        assert!(
            app.show_text_settings,
            "Text button must open the compact text settings window"
        );
        headless_frame(&ctx, &mut app, vec![], t);
        t += 0.05;

        // Collapse the toolbar with the top-right button.
        // The collapse icon sits immediately left of Help, which is left of
        // Settings in the pinned utility group.
        let settings_c = *settings_centers.first().expect("Settings label");
        let collapse_pos = egui::pos2(settings_c.x - 118.0, settings_c.y);
        t = headless_click(&ctx, &mut app, collapse_pos, t);
        assert!(
            app.top_collapsed,
            "collapse button must hide the top toolbar"
        );
        assert!(
            !app.show_text_settings,
            "collapsing also closes floating text settings"
        );
        // Esc restores the toolbar.
        let esc = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        };
        headless_frame(&ctx, &mut app, vec![esc], t);
        t += 0.05;
        headless_frame(&ctx, &mut app, vec![], t);
        t += 0.05;
        assert!(!app.top_collapsed, "Esc must restore the collapsed toolbar");

        // Collapse again and use the small floating restore button.
        t = headless_click(&ctx, &mut app, collapse_pos, t);
        assert!(app.top_collapsed);
        headless_frame(&ctx, &mut app, vec![], t);
        t += 0.05;
        let _ = headless_click(&ctx, &mut app, egui::pos2(1412.0, 64.0), t);
        assert!(
            !app.top_collapsed,
            "the same small button at top-right must restore the toolbar"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn edge_turner_buttons_only_appear_near_them() {
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 700.0));
        let (left, right) = controls::nav_button_rects(view);
        // Middle of the page: both hidden.
        assert!(!Ketab::nav_proximity(left, Some(view.center())));
        assert!(!Ketab::nav_proximity(right, Some(view.center())));
        assert!(!Ketab::nav_proximity(left, None));
        // Far top-left: still hidden because it is not vertically near the pill.
        assert!(!Ketab::nav_proximity(left, Some(egui::pos2(8.0, 8.0))));
        // Near / over each side button: only that side appears.
        let near_left = egui::pos2(left.min.x - 34.0, left.center().y + 24.0);
        let near_right = egui::pos2(right.max.x + 34.0, right.center().y - 24.0);
        assert!(Ketab::nav_proximity(left, Some(near_left)));
        assert!(!Ketab::nav_proximity(right, Some(near_left)));
        assert!(Ketab::nav_proximity(right, Some(near_right)));
        assert!(!Ketab::nav_proximity(left, Some(near_right)));
        assert!(Ketab::nav_proximity(left, Some(left.center())));
        assert!(Ketab::nav_proximity(right, Some(right.center())));
    }

    #[test]
    fn each_typography_setting_changes_real_epub_layout_and_style() {
        let ctx = egui::Context::default();
        let base = app_with(Some(book_path()), "typo-base");
        let base_count = base.doc.as_ref().unwrap().page_count();
        let _ = std::fs::remove_dir_all(&base.data_dir);

        let cases: [(&str, fn(&mut FontSettings)); 4] = [
            ("font size", |f| f.size = 44.0),
            ("line spacing", |f| f.line_spacing = 2.2),
            ("letter spacing", |f| f.letter_spacing = 2.0),
            ("paragraph spacing", |f| f.paragraph_spacing = 24.0),
        ];
        for (name, change) in cases {
            let mut app = app_with(Some(book_path()), "typo-case");
            let old_count = app.doc.as_ref().unwrap().page_count();
            assert_eq!(old_count, base_count);
            let old = app.epub_style.clone();
            change(&mut app.settings.font);
            app.apply_typography(&ctx);
            let new_count = app.doc.as_ref().unwrap().page_count();
            assert!(
                new_count > old_count,
                "{name} must reflow the book: {old_count} -> {new_count}"
            );
            if name == "font size" {
                assert!((app.epub_style.font_size - 44.0).abs() < 1e-6);
                assert!((app.epub_style.font_size - old.font_size).abs() > 1.0);
            } else if name == "line spacing" {
                assert!((app.epub_style.line_spacing - 2.2).abs() < 1e-6);
                assert!((app.epub_style.line_spacing - old.line_spacing).abs() > 0.1);
            } else if name == "letter spacing" {
                assert!((app.epub_style.letter_spacing - 2.0).abs() < 1e-6);
                assert!((app.epub_style.letter_spacing - old.letter_spacing).abs() > 0.1);
            } else {
                assert!((app.epub_style.paragraph_spacing - 24.0).abs() < 1e-6);
                assert!((app.epub_style.paragraph_spacing - old.paragraph_spacing).abs() > 5.0);
            }
            assert!(app
                .text_status
                .as_deref()
                .is_some_and(|s| s.contains("Applied")));
            let _ = std::fs::remove_dir_all(&app.data_dir);
        }
    }

    #[test]
    fn text_settings_edits_apply_automatically_during_normal_ui_frames() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(book_path()), "text-live");
        let old_count = app.doc.as_ref().unwrap().page_count();
        app.show_text_settings = true;
        app.view_size = egui::vec2(1440.0, 803.0);
        // What TextSettingsUi reports when the user drags font size: settings
        // are edited in place and the app receives a typography change.
        app.settings.font.size = 42.0;
        app.settings.font.line_spacing = 1.7;
        app.settings.font.letter_spacing = 0.6;
        app.settings.font.paragraph_spacing = 10.0;
        app.typography_dirty_since = Some(Instant::now() - Duration::from_millis(260));
        headless_frame(&ctx, &mut app, vec![], 1.0);
        let new_count = app.doc.as_ref().unwrap().page_count();
        assert!(
            new_count > old_count,
            "idle frame should apply pending text settings: {old_count} -> {new_count}"
        );
        assert!((app.epub_style.font_size - 42.0).abs() < 1e-6);
        assert!((app.epub_style.line_spacing - 1.7).abs() < 1e-6);
        assert!((app.epub_style.letter_spacing - 0.6).abs() < 1e-6);
        assert!((app.epub_style.paragraph_spacing - 10.0).abs() < 1e-6);
        assert!(app
            .text_status
            .as_deref()
            .is_some_and(|s| s.contains("Applied")));
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn flow_width_default_keeps_classic_geometry_for_every_column_count() {
        let ctx = egui::Context::default();
        for n in 1..=8usize {
            let mut app = flow_app(&format!("flow-default-geometry-{n}"));
            let view = app.view_rect;
            app.set_flow_columns(n, &ctx);
            let st = app.flow_state.as_ref().unwrap();
            assert_eq!(app.settings.flow_width, 0);
            assert_eq!(st.flow_width, 0);
            assert_eq!(
                st.layout.columns, n,
                "0% width keeps exactly the columns chosen on the dial"
            );
            let fit = st.fit_zoom;
            assert!((fit - app.flow_fit_zoom_for(view, n)).abs() < 1e-6);
            let pad_x = FLOW_SIDE_PAD;
            let pad_y = FLOW_TOP_PAD;
            let avail = (view.width() - 2.0 * pad_x - (n as f32 - 1.0) * FLOW_GUTTER).max(100.0);
            let expected_col_w = (avail / (n as f32 * fit)).clamp(FLOW_MIN_COL_W, FLOW_MAX_COL_W);
            assert!(
                (st.layout.col_w - expected_col_w).abs() < 0.02,
                "n={n}: classic column measure"
            );
            assert!(
                (st.layout.col_h - (view.height() - 2.0 * pad_y) / fit).abs() < 0.02,
                "n={n}: classic column height"
            );
            let panes = app.flow_visible_panes(view, 1.0);
            assert_eq!(
                panes.len(),
                n,
                "n={n}: fitted screen shows all parallel columns"
            );
            let mut sorted: Vec<_> = panes.iter().collect();
            sorted.sort_by(|a, b| a.screen.min.x.partial_cmp(&b.screen.min.x).unwrap());
            let first = sorted.first().unwrap();
            assert!(
                (first.screen.min.x - (view.min.x + pad_x)).abs() <= 0.55,
                "n={n}: classic left margin is {pad_x}px"
            );
            assert!(
                (first.screen.min.y - (view.min.y + pad_y)).abs() <= 0.55,
                "n={n}: classic top margin is {pad_y}px"
            );
            if n > 1 {
                assert!(
                    (first.screen.max.y - (view.max.y - pad_y)).abs() <= 0.55,
                    "n={n}: fitted spread keeps classic bottom margin"
                );
                for pair in sorted.windows(2) {
                    let gap = pair[1].screen.min.x - pair[0].screen.max.x;
                    assert!(
                        (gap - FLOW_GUTTER).abs() <= 1.05,
                        "n={n}: classic gutter {FLOW_GUTTER}, got {gap}"
                    );
                }
                assert!(
                    (sorted.last().unwrap().screen.max.x - (view.max.x - pad_x)).abs() <= 0.55,
                    "n={n}: classic right margin"
                );
            }
            let _ = std::fs::remove_dir_all(&app.data_dir);
        }
    }

    #[test]
    fn flow_width_widens_lines_progressively_up_to_full_page_edges() {
        let ctx = egui::Context::default();
        // (columns dial, viewport). The wide viewports prove that the classic
        // 1100-unit cap is relaxed by the width control, while 1440 proves the
        // merge to a single full-page column on a common laptop/desktop size.
        let cases: [(usize, egui::Vec2); 5] = [
            (1, egui::vec2(1920.0, 1000.0)),
            (2, egui::vec2(4000.0, 900.0)),
            (3, egui::vec2(1440.0, 900.0)),
            (4, egui::vec2(1600.0, 900.0)),
            (8, egui::vec2(2560.0, 1000.0)),
        ];
        for (n, size) in cases {
            let mut app = flow_app(&format!("flow-width-widen-{n}"));
            let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), size);
            app.view_rect = view;
            app.set_flow_columns(n, &ctx);
            app.flow_update(view, &ctx, Instant::now());
            app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
            let st = app.flow_state.as_ref().unwrap();
            assert_eq!(
                st.layout.columns, n,
                "n={n}: default width respects the dial"
            );
            let mut line_px = st.layout.col_w * app.zoom;
            if n == 1 {
                assert!((line_px - FLOW_MAX_COL_W * st.fit_zoom).abs() < 0.05, "wide single column starts at the classic readable cap, not the full page: {line_px}");
                assert!(
                    line_px < view.width() * 0.75,
                    "classic single-column cap leaves real room to widen: {line_px} of {}",
                    view.width()
                );
            }
            let mut previous_columns = n;
            for width in [25u8, 50, 75, 100] {
                let anchor = app
                    .current_epub_anchor()
                    .expect("anchor before width change");
                let old_layout = app.flow_state.as_ref().unwrap().layout.clone();
                let old_epoch = app.epoch;
                app.settings.flow_width = width;
                // The normal per-frame structural check must notice Flow width
                // changes for every column count with no special branch.
                app.flow_update(view, &ctx, Instant::now());
                let st = app.flow_state.as_ref().unwrap();
                assert!(
                    !Arc::ptr_eq(&st.layout, &old_layout),
                    "n={n} width {width}% must publish a new layout"
                );
                assert!(
                    app.epoch > old_epoch,
                    "n={n} width {width}% invalidates old raster tiles"
                );
                assert_eq!(st.flow_width, width);
                let expected_columns = flow_effective_columns(n, width);
                assert_eq!(
                    st.columns, expected_columns,
                    "n={n} width {width}%: stored effective columns"
                );
                assert_eq!(
                    st.layout.columns, expected_columns,
                    "n={n} width {width}%: layout parallel columns"
                );
                assert!(
                    expected_columns <= previous_columns,
                    "n={n}: width freedom never adds columns"
                );
                previous_columns = expected_columns;
                assert!(
                    (app.zoom - st.fit_zoom).abs() < 1e-5,
                    "n={n} width {width}%: default camera refits"
                );
                let cursor = st.cursor.as_ref().expect("cursor survives width reflow");
                assert_eq!(
                    cursor.token, anchor,
                    "n={n} width {width}%: reading passage anchored"
                );
                assert_eq!(
                    Some(cursor.pos),
                    st.layout.locate_anchor(&anchor),
                    "n={n} width {width}%: cursor relocated"
                );
                assert_eq!(
                    app.page,
                    cursor
                        .pos
                        .source_page
                        .min(app.doc.as_ref().unwrap().page_count() - 1)
                );
                let new_line_px = st.layout.col_w * app.zoom;
                assert!(
                    new_line_px > line_px + 0.5,
                    "n={n} width {width}%: lines grow monotonically: {line_px} -> {new_line_px}"
                );
                line_px = new_line_px;
                let rect = flow_pos_rect(&app, view, cursor.pos)
                    .expect("anchored block on the active row");
                assert!(
                    rect.intersect(view).width() > 1.0 && rect.intersect(view).height() > 1.0,
                    "n={n} width {width}%: anchored passage remains visible"
                );
            }
            let st = app.flow_state.as_ref().unwrap();
            assert_eq!(
                st.layout.columns, 1,
                "n={n}: 100% width reaches one full-page column"
            );
            assert_eq!(st.flow_width, 100);
            assert!(
                (st.layout.col_w * app.zoom - view.width()).abs() < 0.05,
                "n={n}: full-page line spans the complete viewport width: {}",
                st.layout.col_w * app.zoom
            );
            let (min_x, _, min_y, _) = flow_limits(&app, view);
            assert!(
                min_x.abs() < 0.01 && min_y.abs() < 0.01,
                "n={n}: maximum width removes outer margins"
            );
            let panes = app.flow_visible_panes(view, 1.0);
            assert!(!panes.is_empty());
            for pane in &panes {
                assert_eq!(pane.clip, view);
                assert!(
                    (pane.screen.min.x - view.min.x).abs() <= 0.01,
                    "n={n}: full-page text starts at the viewport's left edge: {}",
                    pane.screen.min.x
                );
                assert!(
                    (pane.screen.max.x - view.max.x).abs() <= 0.55,
                    "n={n}: full-page text reaches the viewport's right edge: {}",
                    pane.screen.max.x
                );
            }
            // Maximum width is baked into the fitted layout: pure zoom still
            // never reflows, and Reset returns to the same full-page fit.
            let full_ptr = flow_ptr(&app);
            let full_epoch = app.epoch;
            let full_cursor = st.cursor.clone();
            let full_page = app.page;
            let full_fit = st.fit_zoom;
            app.flow_set_zoom(full_fit * 1.7, view, &ctx);
            app.flow_update(view, &ctx, Instant::now());
            let st = app.flow_state.as_ref().unwrap();
            assert!((app.zoom - full_fit * 1.7).abs() < 1e-4);
            assert_eq!(
                flow_ptr(&app),
                full_ptr,
                "n={n}: zoom after width change reuses the exact layout"
            );
            assert_eq!(
                app.epoch, full_epoch,
                "n={n}: zoom after width change keeps the tile generation"
            );
            assert_eq!(st.cursor, full_cursor);
            assert_eq!(app.page, full_page);
            app.flow_reset_default_zoom(view, &ctx);
            assert_eq!(flow_ptr(&app), full_ptr);
            assert_eq!(app.epoch, full_epoch);
            assert_eq!(app.page, full_page);
            assert!((app.zoom - full_fit).abs() < 1e-5);
            let _ = std::fs::remove_dir_all(&app.data_dir);
        }
    }

    #[test]
    fn flow_width_custom_zoom_keeps_physical_zoom_and_pans_edge_to_edge() {
        let ctx = egui::Context::default();
        for n in [1usize, 2, 3, 8] {
            let mut app = flow_app(&format!("flow-width-max-pan-{n}"));
            let view = app.view_rect;
            app.set_flow_columns(n, &ctx);
            app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
            let initial_fit = app.flow_state.as_ref().unwrap().fit_zoom;
            app.flow_set_zoom(initial_fit * 1.6, view, &ctx);
            let custom_zoom = app.zoom;
            let canonical = app.current_epub_anchor().expect("Flow cursor token");
            let old_layout = app.flow_state.as_ref().unwrap().layout.clone();
            let old_epoch = app.epoch;
            app.settings.flow_width = 100;
            app.flow_update(view, &ctx, Instant::now());
            let st = app.flow_state.as_ref().unwrap();
            assert_eq!(st.flow_width, 100);
            assert_eq!(
                st.layout.columns, 1,
                "n={n}: maximum width merges parallel columns into one full-page column"
            );
            assert!(
                !Arc::ptr_eq(&st.layout, &old_layout),
                "n={n}: maximum width publishes new fitted geometry even with custom zoom"
            );
            assert_eq!(
                app.epoch,
                old_epoch + 1,
                "n={n}: maximum width invalidates old tiles once"
            );
            assert!(
                (app.zoom - custom_zoom).abs() < 1e-4,
                "n={n}: custom physical zoom preserved across the width change"
            );
            assert!(app.flow_zoom_custom);
            let cursor = st
                .cursor
                .as_ref()
                .expect("cursor survives the width change");
            assert_eq!(cursor.token, canonical);
            assert_eq!(st.layout.locate_anchor(&canonical), Some(cursor.pos));
            assert_eq!(
                app.page,
                cursor
                    .pos
                    .source_page
                    .min(app.doc.as_ref().unwrap().page_count() - 1)
            );
            let fit = st.fit_zoom;
            let (min_x, max_x, min_y, max_y) = flow_limits(&app, view);
            assert!(
                min_x.abs() < 0.01 && min_y.abs() < 0.01,
                "n={n}: maximum width has zero outer camera bounds"
            );
            assert!(st.camera_x >= min_x - 0.02 && st.camera_x <= max_x + 0.02);
            assert!(st.camera_y >= min_y - 0.02 && st.camera_y <= max_y + 0.02);
            let custom_ptr = flow_ptr(&app);
            app.flow_reset_default_zoom(view, &ctx);
            let st = app.flow_state.as_ref().unwrap();
            assert_eq!(
                flow_ptr(&app),
                custom_ptr,
                "n={n}: Reset returns to the fitted full-page camera without reflow"
            );
            assert_eq!(app.epoch, old_epoch + 1);
            assert_eq!(
                st.cursor.as_ref().map(|c| c.token.as_str()),
                Some(canonical.as_str())
            );
            assert!(
                (app.zoom - fit).abs() < 1e-5,
                "n={n}: Reset restores the fitted single-column scale"
            );
            assert!(
                st.camera_x.abs() < 0.01,
                "n={n}: fitted full-page camera is horizontally edge-to-edge"
            );
            let panes = app.flow_visible_panes(view, 1.0);
            assert!(!panes.is_empty());
            let left = panes
                .iter()
                .map(|p| p.screen.min.x)
                .fold(f32::INFINITY, f32::min);
            let right = panes
                .iter()
                .map(|p| p.screen.max.x)
                .fold(f32::NEG_INFINITY, f32::max);
            assert!((left - view.min.x).abs() <= 0.55 && (right - view.max.x).abs() <= 0.55, "n={n}: fitted full-page column reaches both viewport edges: {left}..{right} in {view:?}");
            app.flow_set_zoom(fit * 1.7, view, &ctx);
            // Start at the top of the continuous single-column strip.
            assert!(app.flow_goto_row(0, view));
            let (min_x, max_x, min_y, max_y) = flow_limits(&app, view);
            assert!(
                min_x.abs() < 0.01 && min_y.abs() < 0.01,
                "n={n}: maximum width leaves zero top-left camera margin: ({min_x}, {min_y})"
            );
            assert!(
                max_x > 10.0 && max_y > 10.0,
                "n={n}: magnified full-width content pans on both axes"
            );
            let st = app.flow_state.as_ref().unwrap();
            assert!(
                st.camera_x.abs() < 0.01 && st.camera_y.abs() < 0.01,
                "n={n}: magnified home hugs the top-left viewport edges"
            );
            let home = app.flow_visible_panes(view, 1.0);
            assert!(!home.is_empty());
            assert!((home[0].screen.min.x - view.min.x).abs() < 0.55);
            assert!((home[0].screen.min.y - view.min.y).abs() < 0.55);
            // Pull the camera all the way to the bottom-right content bounds.
            let applied = app.flow_pan_by(-1_000_000.0, -1_000_000.0, view);
            assert!(applied.x < -10.0 && applied.y < -10.0);
            let st = app.flow_state.as_ref().unwrap();
            assert!(
                (st.camera_x - max_x).abs() < 0.02 && (st.camera_y - max_y).abs() < 0.02,
                "n={n}: camera reaches the maximum-width camera bounds exactly"
            );
            let mut panes = app.flow_visible_panes(view, 1.0);
            panes.sort_by(|a, b| a.screen.max.x.partial_cmp(&b.screen.max.x).unwrap());
            let rightmost = panes.last().unwrap();
            assert!(
                (rightmost.screen.max.x - view.max.x).abs() <= 0.55,
                "n={n}: at the right camera bound the last column touches the right edge: {} vs {}",
                rightmost.screen.max.x,
                view.max.x
            );
            let mut by_bottom = panes.clone();
            by_bottom.sort_by(|a, b| a.screen.max.y.partial_cmp(&b.screen.max.y).unwrap());
            let bottommost = by_bottom.last().unwrap();
            assert!((bottommost.screen.max.y - view.max.y).abs() <= 0.55, "n={n}: at the bottom camera bound the last visible row touches the bottom edge: {} vs {}", bottommost.screen.max.y, view.max.y);
            let last_col = app
                .flow_state
                .as_ref()
                .unwrap()
                .layout
                .column_count
                .saturating_sub(1);
            assert_eq!(
                bottommost.page & !(FLOW_PAGE_BIT as usize),
                last_col,
                "n={n}: single full-width Flow reaches its last continuation column at the bottom"
            );
            let _ = std::fs::remove_dir_all(&app.data_dir);
        }
    }

    #[test]
    fn flow_width_slider_reflows_live_through_real_text_settings_ui() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(book_path()), "flow-width-live-ui");
        app.settings.flow_columns = 3;
        app.enter_flow(&ctx);
        app.show_text_settings = true;
        let mut t = 1.0;
        let mut output = None;
        for _ in 0..5 {
            output = Some(headless_frame_out(&ctx, &mut app, vec![], t));
            t += 0.05;
        }
        let mut output = output.expect("headless frame output");
        let view = app.view_rect;
        assert!(app.is_flow() && app.show_text_settings);
        let st = app
            .flow_state
            .as_ref()
            .expect("Flow layout built by the real UI");
        assert_eq!(st.layout.columns, 3);
        assert_eq!(st.flow_width, 0);
        assert_eq!(app.settings.flow_width, 0);
        // Jump while the popup is floating above the reader; the popup does
        // not resize the Flow viewport.
        app.flow_jump_to_page(app.doc.as_ref().unwrap().page_count() / 2);
        app.flow_reset_default_zoom(view, &ctx);
        let canonical = app.current_epub_anchor().expect("Flow cursor token");
        let page = app.page;
        let old_layout = app.flow_state.as_ref().unwrap().layout.clone();
        let old_epoch = app.epoch;
        let old_fit = app.flow_state.as_ref().unwrap().fit_zoom;
        let old_col_w = old_layout.col_w;

        // The actual painted compact popup: locate its "Flow width" row and
        // drag that slider from its midpoint press to the far-right 100% end.
        let mut label_center = text_centers(&output, "Flow width").into_iter().next();
        for _ in 0..3 {
            if label_center.is_some() {
                break;
            }
            output = headless_frame_out(&ctx, &mut app, vec![], t);
            t += 0.05;
            label_center = text_centers(&output, "Flow width").into_iter().next();
        }
        let label_center =
            label_center.expect("real Text settings popup paints the Flow width row");
        let popup = ctx
            .memory(|m| m.area_rect(egui::Id::new("Text settings")))
            .expect("Text settings popup rect");
        assert!(
            popup.contains(label_center),
            "Flow width label inside popup: {label_center:?} in {popup:?}"
        );
        let content_left = popup.left() + 13.0;
        let slider_width = 344.0 - 120.0 - 6.0 - 64.0 - 6.0;
        let slider_pos = egui::pos2(
            content_left + 120.0 + 6.0 + slider_width * 0.5,
            label_center.y,
        );
        let target = egui::pos2(
            (ctx.screen_rect().right() - 2.0).min(popup.right() + 90.0),
            label_center.y,
        );
        assert!(popup.contains(slider_pos) && !popup.contains(target));
        headless_frame_out(
            &ctx,
            &mut app,
            vec![egui::Event::PointerMoved(slider_pos)],
            t,
        );
        t += 0.04;
        let press = egui::Event::PointerButton {
            pos: slider_pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        };
        headless_frame_out(&ctx, &mut app, vec![press], t);
        t += 0.04;
        assert!(
            app.show_text_settings,
            "pressing the width slider must not dismiss the popup"
        );
        assert!(app.is_flow());
        let mid_width = app.settings.flow_width;
        assert!(
            (25..=75).contains(&mid_width),
            "pressing the slider midpoint sets a middle width, got {mid_width}"
        );
        headless_frame_out(&ctx, &mut app, vec![egui::Event::PointerMoved(target)], t);
        t += 0.04;
        let release = egui::Event::PointerButton {
            pos: target,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        };
        headless_frame_out(&ctx, &mut app, vec![release], t);
        t += 0.04;
        for _ in 0..3 {
            headless_frame_out(&ctx, &mut app, vec![], t);
            t += 0.04;
        }
        assert_eq!(
            app.settings.flow_width, 100,
            "dragging the real slider to the far right reaches 100%"
        );
        assert!(app.show_text_settings, "real slider drag stays open");
        assert!(app.is_flow());
        let st = app.flow_state.as_ref().expect("Flow layout still active");
        assert_eq!(
            st.flow_width, 100,
            "real UI width-only outcome reflowed Flow live"
        );
        assert_eq!(
            st.layout.columns, 1,
            "3-column Flow merges to one full-page column at 100% width"
        );
        assert!(
            !Arc::ptr_eq(&st.layout, &old_layout),
            "live slider edit publishes new geometry"
        );
        assert!(
            app.epoch > old_epoch,
            "old Flow tiles invalidated after live width reflow"
        );
        assert!(
            st.layout.col_w * app.zoom > old_col_w * old_fit,
            "Flow text lines widen substantially as width is dragged to 100%"
        );
        assert!(
            (app.zoom - st.fit_zoom).abs() < 1e-5,
            "non-custom layout refits to the new single-column baseline"
        );
        assert!(
            (st.fit_zoom - old_fit).abs() > 0.01,
            "merging to one column uses the single-column fitted scale"
        );
        let cursor = st
            .cursor
            .as_ref()
            .expect("canonical cursor survives live UI reflow");
        assert_eq!(cursor.token, canonical);
        assert_eq!(st.layout.locate_anchor(&canonical), Some(cursor.pos));
        assert_eq!(
            app.page,
            cursor
                .pos
                .source_page
                .min(app.doc.as_ref().unwrap().page_count() - 1)
        );
        assert_eq!(
            app.page, page,
            "live UI width reflow preserves the mapped source page"
        );
        assert!(
            app.typography_dirty_since.is_none(),
            "width-only slider edit must not schedule a full EPUB typography reload"
        );
        // Real UI's fitted maximum-width draw list spans the complete viewport.
        let viewport = app.view_rect;
        assert!((viewport.width() - view.width()).abs() < 1.0);
        let panes = app.flow_visible_panes(viewport, 1.0);
        assert!(!panes.is_empty());
        let left = panes
            .iter()
            .map(|p| p.screen.min.x)
            .fold(f32::INFINITY, f32::min);
        let right = panes
            .iter()
            .map(|p| p.screen.max.x)
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            (left - viewport.min.x).abs() < 0.55,
            "full-page column starts at the left edge: {left}"
        );
        assert!(
            (right - viewport.max.x).abs() < 0.55,
            "full-page column reaches the right edge: {right}"
        );
        let (min_x, _, min_y, _) = flow_limits(&app, viewport);
        assert!(
            min_x.abs() < 0.01 && min_y.abs() < 0.01,
            "maximum width leaves zero camera margins"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn scroll_and_single_typography_changes_keep_the_anchored_passage() {
        let ctx = egui::Context::default();
        // --- Continuous Scroll: every property keeps the same line at viewport centre.
        let mut app = app_with(Some(book_path()), "typo-anchor-scroll");
        app.view_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 720.0));
        let view = app.view_rect;
        app.scroll = true;
        app.rebuild_layout();
        app.zoom = 0.73;
        app.fit = Fit::Free;
        app.pending_scroll_page = None;
        let deep_page = (app.doc.as_ref().unwrap().page_count() * 3 / 4).max(2);
        app.scroll_to_page(deep_page);
        app.scroll_y += 100.0;
        app.clamp_scroll(view);
        app.refresh_current_page(view);
        let changes: [(&str, fn(&mut FontSettings)); 4] = [
            ("font size", |f| f.size = 40.0),
            ("line spacing", |f| f.line_spacing = 1.8),
            ("letter spacing", |f| f.letter_spacing = 0.6),
            ("paragraph spacing", |f| f.paragraph_spacing = 12.0),
        ];
        for (name, change) in changes {
            let token_before = app.current_epub_anchor().expect("scroll anchor token");
            let doc_before = app.doc.clone().unwrap();
            let loc_before = doc_before
                .locate_anchor_fixed(&token_before)
                .expect("token locates before");
            assert_eq!(
                loc_before.page, app.page,
                "{name}: anchor starts on the current page"
            );
            change(&mut app.settings.font);
            app.apply_typography(&ctx);
            let doc = app.doc.clone().unwrap();
            let loc = doc
                .locate_anchor_fixed(&token_before)
                .expect("same token resolves in new typography");
            assert_eq!(
                app.page, loc.page,
                "{name}: scroll status follows the anchored passage"
            );
            let (page, fy) = app
                .scroll_anchor(view.center(), view)
                .expect("centre anchor after reflow");
            assert_eq!(
                page, loc.page,
                "{name}: the anchored line is on the page under the viewport centre"
            );
            let (_, ph) = doc.page_size(page);
            assert!(
                (fy * ph - loc.y).abs() < 2.5,
                "{name}: anchored line should stay at viewport centre: {} vs {}",
                fy * ph,
                loc.y
            );
            let token_after = app.current_epub_anchor().expect("anchor after reflow");
            assert_eq!(
                doc.locate_anchor_fixed(&token_after).unwrap().page,
                loc.page,
                "{name}: new anchor is on the same page"
            );
            assert!(
                app.scroll_y > 0.0,
                "{name}: we did not jump to the top of the book"
            );
        }
        let _ = std::fs::remove_dir_all(&app.data_dir);

        // --- Single page mode: loaded page contains the anchored passage after growth.
        let mut single = app_with(Some(book_path()), "typo-anchor-single");
        single.view_rect =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 720.0));
        single.page = (single.doc.as_ref().unwrap().page_count() / 3).max(2);
        single.zoom = 1.0;
        single.fit = Fit::Free;
        let (pw, ph) = single.page_size_of(single.page);
        single.center = egui::vec2(pw * 0.5, ph * 0.5);
        let token = single
            .current_epub_anchor()
            .expect("single-page anchor token");
        let old_page = single.page;
        single.settings.font.size = 44.0;
        single.settings.font.line_spacing = 1.8;
        single.apply_typography(&ctx);
        let doc = single.doc.clone().unwrap();
        let loc = doc
            .locate_anchor_fixed(&token)
            .expect("anchor locates in larger type");
        assert_eq!(
            single.page, loc.page,
            "single mode displays the page holding the anchored passage"
        );
        assert_ne!(
            single.page, old_page,
            "larger type paginates differently yet keeps the passage"
        );
        let token_after = single.current_epub_anchor().expect("displayed-page anchor");
        assert_eq!(
            doc.locate_anchor_fixed(&token_after).unwrap().page,
            single.page
        );
        let _ = std::fs::remove_dir_all(&single.data_dir);
    }

    #[test]
    fn bookmark_and_note_context_restores_typography_and_passage() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "mark-restore");
        app.view_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 720.0));
        let view = app.view_rect;
        app.scroll = true;
        app.rebuild_layout();
        app.zoom = 0.8;
        app.fit = Fit::Free;
        let saved_start = (app.doc.as_ref().unwrap().page_count() * 4 / 5).max(2);
        app.scroll_to_page(saved_start);
        app.scroll_y += 120.0;
        app.clamp_scroll(view);
        app.refresh_current_page(view);

        app.settings.font.family = "sans".into();
        app.settings.font.size = 36.0;
        app.settings.font.line_spacing = 1.7;
        app.settings.font.letter_spacing = 0.5;
        app.settings.font.paragraph_spacing = 10.0;
        app.apply_typography(&ctx);
        let mark_ctx = app.current_mark_context();
        let saved_t = mark_ctx
            .typography
            .clone()
            .expect("EPUB bookmark saves typography");
        let saved_anchor = mark_ctx
            .anchor
            .clone()
            .expect("EPUB bookmark saves semantic anchor");
        let saved_page = app.page;
        let key = app.doc_key.clone();
        assert!(app
            .annotations
            .add_bookmark_with_context(&key, saved_page, &mark_ctx));
        assert!(app.annotations.is_bookmarked(&key, saved_page));
        let stored = app
            .annotations
            .bookmark_context(&key, saved_page)
            .cloned()
            .expect("bookmark context stored");
        assert_eq!(stored.typography.as_ref(), Some(&saved_t));
        assert_eq!(stored.anchor.as_deref(), Some(saved_anchor.as_str()));
        let loc_saved = app
            .doc
            .as_ref()
            .unwrap()
            .locate_anchor_fixed(&saved_anchor)
            .unwrap();
        assert_eq!(loc_saved.page, saved_page);

        // Somebody changes text settings and moves elsewhere in the book.
        app.settings.font = FontSettings::default();
        app.apply_typography(&ctx);
        app.go_to_document_page(5, &ctx);
        assert_ne!(
            SavedTypography::from_font_settings(&app.settings.font),
            saved_t
        );
        assert_ne!(app.page, saved_page);

        // Clicking the bookmark in Notes/Bookmarks hands this payload to the app.
        let jump = DocJump {
            page: saved_page,
            kind: JumpKind::Bookmark,
            typography: Some(saved_t.clone()),
            anchor: Some(saved_anchor.clone()),
        };
        app.handle_doc_jump(jump, &ctx);
        assert_eq!(
            SavedTypography::from_font_settings(&app.settings.font),
            saved_t,
            "saved text settings were restored"
        );
        assert!((app.epub_style.font_size - 36.0).abs() < 1e-6);
        assert!((app.epub_style.line_spacing - 1.7).abs() < 1e-6);
        assert!((app.epub_style.letter_spacing - 0.5).abs() < 1e-6);
        assert!((app.epub_style.paragraph_spacing - 10.0).abs() < 1e-6);
        let doc = app.doc.clone().unwrap();
        let loc = doc
            .locate_anchor_fixed(&saved_anchor)
            .expect("passage resolves under saved typography");
        assert_eq!(
            app.page, loc.page,
            "restored layout lands on the saved passage's page"
        );
        let (page, fy) = app
            .scroll_anchor(view.center(), view)
            .expect("centre after mark jump");
        assert_eq!(page, loc.page);
        let (_, ph) = doc.page_size(page);
        assert!(
            (fy * ph - loc.y).abs() < 2.5,
            "marked passage sits under the viewport centre"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn contents_jump_in_scroll_keeps_zoom_and_target_when_sidebar_opens_and_closes() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(book_path()), "contents-scroll");
        app.fit_window = false;
        let size = egui::vec2(1538.0, 980.0);
        let mut t = 1.0;
        let frame = |app: &mut Ketab, t: f64| {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), size)),
                time: Some(t),
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| app.ui_frame(ctx));
        };
        for _ in 0..4 {
            frame(&mut app, t);
            t += 0.05;
        }
        assert!(
            (app.view_rect.width() - 1538.0).abs() < 2.0,
            "full viewer before sidebar: {}",
            app.view_rect.width()
        );
        app.set_view_mode(true, &ctx);
        for _ in 0..4 {
            frame(&mut app, t);
            t += 0.05;
        }
        app.reset_zoom(app.view_rect, &ctx);
        for _ in 0..3 {
            frame(&mut app, t);
            t += 0.05;
        }
        let reset_zoom = app.zoom;
        assert!(
            (reset_zoom - 1.53).abs() < 0.01,
            "Reset at 1538 px should be ~153%, got {reset_zoom}"
        );

        // Open Contents: the sidebar narrows the viewer, but Reset's zoom must stay the same.
        app.toggle_panel(PanelTab::Contents, &ctx);
        for _ in 0..4 {
            frame(&mut app, t);
            t += 0.05;
        }
        assert!(app.doc_panel.open);
        assert!(
            app.view_rect.width() < 1350.0,
            "sidebar really narrowed the viewer: {}",
            app.view_rect.width()
        );
        assert!(
            (app.zoom - reset_zoom).abs() < 1e-4,
            "opening Contents must not change the Reset zoom: {} vs {}",
            app.zoom,
            reset_zoom
        );

        // Jump to a chapter far away while Contents is open.
        let target = app.doc.as_ref().unwrap().page_count().saturating_sub(2);
        app.go_to_document_page(target, &ctx);
        for _ in 0..3 {
            frame(&mut app, t);
            t += 0.05;
        }
        assert_eq!(app.page, target);
        let anchor_open = app
            .scroll_anchor(app.view_rect.center(), app.view_rect)
            .expect("anchor with sidebar open");
        assert_eq!(anchor_open.0, target);
        assert_eq!(
            app.scroll_anchor(app.view_rect.min + egui::vec2(0.0, 1.0), app.view_rect)
                .map(|a| a.0),
            Some(target),
            "target chapter starts at the top of the viewer"
        );

        // Close Contents: zoom, scroll and status must stay exactly where the reader was.
        app.toggle_panel(PanelTab::Contents, &ctx);
        for _ in 0..4 {
            frame(&mut app, t);
            t += 0.05;
        }
        assert!(!app.doc_panel.open);
        assert!(
            (app.view_rect.width() - 1538.0).abs() < 2.0,
            "full viewer restored: {}",
            app.view_rect.width()
        );
        assert!(
            (app.zoom - reset_zoom).abs() < 1e-4,
            "closing Contents keeps the same Reset zoom: {} vs {}",
            app.zoom,
            reset_zoom
        );
        assert_eq!(
            app.page, target,
            "closing Contents must not jump to another chapter"
        );
        let anchor_closed = app
            .scroll_anchor(app.view_rect.center(), app.view_rect)
            .expect("anchor with sidebar closed");
        assert_eq!(anchor_closed.0, target);
        assert!((anchor_closed.1 - anchor_open.1).abs() < 0.002, "same passage stays at viewport centre after closing: {anchor_open:?} -> {anchor_closed:?}");
        assert_eq!(
            app.scroll_anchor(app.view_rect.min + egui::vec2(0.0, 1.0), app.view_rect)
                .map(|a| a.0),
            Some(target)
        );

        // Reopening Contents shows the same place and passage, without teleporting.
        app.toggle_panel(PanelTab::Contents, &ctx);
        for _ in 0..4 {
            frame(&mut app, t);
            t += 0.05;
        }
        assert!(app.doc_panel.open);
        assert_eq!(app.page, target);
        assert!((app.zoom - reset_zoom).abs() < 1e-4);
        let anchor_reopen = app
            .scroll_anchor(app.view_rect.center(), app.view_rect)
            .expect("anchor after reopening");
        assert_eq!(anchor_reopen.0, target);
        assert!(
            (anchor_reopen.1 - anchor_closed.1).abs() < 0.002,
            "reopening does not move the reader: {anchor_closed:?} -> {anchor_reopen:?}"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn single_mode_turners_have_generous_click_zones_and_actually_turn_pages() {
        let mut app = app_with(Some(book_path()), "nav-easy");
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 700.0));
        app.view_rect = view;
        app.page = 5;
        app.fit = Fit::Free;
        app.settings.show_scrubber = false;
        let (left, right) = controls::nav_button_rects(view);
        assert!(
            left.width() >= 50.0 && left.height() >= 88.0,
            "turners are larger and easier to see"
        );
        // A click clearly outside the painted pill but inside its generous hit zone turns the page.
        let near_next = egui::pos2(right.min.x - 14.0, right.max.y + 16.0);
        assert!(!right.contains(near_next));
        assert!(Ketab::nav_proximity(right, Some(near_next)));
        assert_eq!(app.overlay_hit(view, near_next), OverlayHit::Next);
        app.handle_overlay_click(view, near_next);
        assert_eq!(app.page, 6, "easy-area click turns to the next page");
        let near_prev = egui::pos2(left.max.x + 12.0, left.min.y - 16.0);
        assert!(!left.contains(near_prev));
        assert_eq!(app.overlay_hit(view, near_prev), OverlayHit::Prev);
        app.handle_overlay_click(view, near_prev);
        assert_eq!(app.page, 5, "easy-area click turns to the previous page");
        // Even far into the side region the buttons are revealed, but the middle remains clean.
        let trigger = egui::pos2(right.min.x - 120.0, view.center().y - 110.0);
        assert!(Ketab::nav_proximity(right, Some(trigger)));
        assert!(!Ketab::nav_proximity(right, Some(view.center())));
        // The scrubber thumb keeps priority over the enlarged right turner hit zone.
        app.settings.show_scrubber = true;
        app.scrubber_progress = 0.5;
        let thumb_center = app.scrubber.thumb_rect(view, 0.5).center();
        assert_eq!(app.overlay_hit(view, thumb_center), OverlayHit::Scrubber);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    // -- Optional downloadable reading fonts (offline fixture transports) -----

    struct OptionalFixtureTransport {
        key: &'static str,
        assets: Vec<Vec<u8>>,
        tamper_role: Option<usize>,
        delay: Duration,
    }

    impl OptionalFixtureTransport {
        fn new(key: &'static str, tamper_role: Option<usize>, delay: Duration) -> Self {
            let assets = crate::fonts::FACE_ROLES
                .iter()
                .map(|role| {
                    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join(format!("assets/fonts/{key}/{role}.deflate"));
                    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
                })
                .collect();
            Self {
                key,
                assets,
                tamper_role,
                delay,
            }
        }
    }

    impl crate::font_download::FontTransport for OptionalFixtureTransport {
        fn get(
            &mut self,
            url: &str,
            expected_bytes: usize,
            on_chunk: &mut dyn FnMut(&[u8]),
        ) -> Result<(), String> {
            if !self.delay.is_zero() {
                std::thread::sleep(self.delay);
            }
            let role = crate::fonts::FACE_ROLES
                .iter()
                .position(|role| url.ends_with(&format!("/{}/{role}.deflate", self.key)))
                .ok_or_else(|| format!("unexpected fixture URL {url}"))?;
            let mut bytes = self.assets[role].clone();
            if self.tamper_role == Some(role) {
                let last = bytes.len() - 1;
                bytes[last] ^= 0xFF;
            }
            if bytes.len() != expected_bytes {
                return Err("fixture transport size mismatch".into());
            }
            for chunk in bytes.chunks(8192) {
                on_chunk(chunk);
            }
            Ok(())
        }
    }

    fn face_signature(face: &ab_glyph::FontArc, text: &str) -> [u8; 32] {
        use ab_glyph::{Font, OutlineCurve};
        use sha2::{Digest, Sha256};
        fn point(hasher: &mut Sha256, p: ab_glyph::Point) {
            hasher.update(p.x.to_bits().to_le_bytes());
            hasher.update(p.y.to_bits().to_le_bytes());
        }
        let mut hasher = Sha256::new();
        for ch in text.chars() {
            let glyph = face.glyph_id(ch);
            hasher.update(glyph.0.to_le_bytes());
            hasher.update(face.h_advance_unscaled(glyph).to_bits().to_le_bytes());
            let Some(outline) = face.outline(glyph) else {
                continue;
            };
            for curve in outline.curves {
                match curve {
                    OutlineCurve::Line(a, b) => {
                        hasher.update([0u8]);
                        point(&mut hasher, a);
                        point(&mut hasher, b);
                    }
                    OutlineCurve::Quad(a, b, c) => {
                        hasher.update([1u8]);
                        point(&mut hasher, a);
                        point(&mut hasher, b);
                        point(&mut hasher, c);
                    }
                    OutlineCurve::Cubic(a, b, c, d) => {
                        hasher.update([2u8]);
                        point(&mut hasher, a);
                        point(&mut hasher, b);
                        point(&mut hasher, c);
                        point(&mut hasher, d);
                    }
                }
            }
        }
        hasher.finalize().into()
    }

    /// Pump real UI frames until a background fixture download reaches `done`.
    fn pump_optional_download(
        ctx: &egui::Context,
        app: &mut Ketab,
        mut done: impl FnMut(&Ketab) -> bool,
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut time = 100.0;
        while Instant::now() < deadline {
            headless_frame(ctx, app, vec![], time);
            time += 1.0 / 60.0;
            if done(app) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        done(app)
    }

    #[test]
    fn optional_font_download_success_selects_family_and_reflows_epub() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "optional-success");
        assert!(app.doc.is_some());
        assert_eq!(app.settings.font.family, "serif");
        let old_label = app.font_label.clone();
        let old_sig = face_signature(&app.epub_style.body, "Hamburgefonstiv");
        app.show_text_settings = true;

        app.start_optional_font_download_with(
            "lora",
            true,
            OptionalFixtureTransport::new("lora", None, Duration::from_millis(15)),
            &ctx,
        );
        // The worker is detached: right after starting, the book still uses the
        // old font and no settings have changed yet.
        assert_eq!(app.settings.font.family, "serif");
        assert_eq!(app.font_label, old_label);
        assert!(app.font_downloads.is_active());
        assert_eq!(app.pending_font_select.as_deref(), Some("lora"));
        assert!(app
            .font_status
            .as_deref()
            .is_some_and(|s| s.contains("Downloading Lora")));

        let done = pump_optional_download(&ctx, &mut app, |app| {
            !app.font_downloads.is_active() && app.settings.font.family == "lora"
        });
        assert!(done, "fixture download must complete and select Lora");
        assert!(fonts::is_installed(&app.data_dir, "lora"));
        assert_eq!(app.settings.font.family, "lora");
        assert_eq!(app.font_label, "Lora");
        assert!(app.pending_font_select.is_none());
        assert!(app.tracked_font_download.is_none());
        let status = app.font_status.clone().unwrap_or_default();
        assert!(
            status.contains("Lora downloaded and applied"),
            "unexpected status: {status}"
        );
        let text_status = app.text_status.clone().unwrap_or_default();
        assert!(
            text_status.contains("Downloaded Lora") && text_status.contains("Applied"),
            "unexpected popup status: {text_status}"
        );
        // The real EPUB layout now carries Lora's four faces, and the book was
        // rebuilt through the normal typography reflow path.
        let expected = fonts::resolve(
            &crate::settings::FontSettings {
                family: "lora".into(),
                ..Default::default()
            },
            &app.data_dir,
        );
        assert_eq!(expected.family_label, "Lora");
        assert_eq!(
            face_signature(&app.epub_style.body, "Hamburgefonstiv"),
            face_signature(&expected.body, "Hamburgefonstiv")
        );
        assert_ne!(
            face_signature(&app.epub_style.bold, "Hamburgefonstiv"),
            face_signature(&app.epub_style.body, "Hamburgefonstiv")
        );
        assert_ne!(
            face_signature(&app.epub_style.italic, "Hamburgefonstiv"),
            face_signature(&app.epub_style.body, "Hamburgefonstiv")
        );
        assert_ne!(
            face_signature(&app.epub_style.body, "Hamburgefonstiv"),
            old_sig,
            "body face must change from the fallback serif"
        );
        let new_doc = app.doc.as_ref().expect("EPUB remains open after reflow");
        assert!(new_doc.page_count() > 0);
        assert!(
            app.text_status
                .as_deref()
                .is_some_and(|s| s.contains(&new_doc.page_count().to_string())),
            "status should report applied pages"
        );
        assert_eq!(
            app.page, 0,
            "initial passage remains at the start of the synthetic book"
        );
        // Persist to the test data directory and reload: the optional key remains valid.
        app.settings
            .save_to(&app.data_dir.join("settings.json"))
            .unwrap();
        let reloaded = AppSettings::load_from(&app.data_dir.join("settings.json"));
        assert_eq!(reloaded.font.family, "lora");
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn catalogue_download_without_selection_installs_only_and_already_installed_selection_works() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "optional-catalogue");
        let old_sig = face_signature(&app.epub_style.body, "Hamburgefonstiv");
        app.start_optional_font_download_with(
            "atkinson",
            false,
            OptionalFixtureTransport::new("atkinson", None, Duration::from_millis(5)),
            &ctx,
        );
        let done = pump_optional_download(&ctx, &mut app, |app| !app.font_downloads.is_active());
        assert!(done);
        assert!(fonts::is_installed(&app.data_dir, "atkinson"));
        assert_eq!(
            app.settings.font.family, "serif",
            "Download button only installs; it must not switch the book"
        );
        assert_eq!(app.font_label, "Serif");
        assert_eq!(
            face_signature(&app.epub_style.body, "Hamburgefonstiv"),
            old_sig
        );
        assert!(app
            .font_status
            .as_deref()
            .is_some_and(|s| s.contains("Atkinson Hyperlegible downloaded. Choose it")));
        assert!(app.pending_font_select.is_none());

        // Clicking the now-installed family in a selector arrives as a normal
        // typography change. Also cover the race where the download finished
        // just before a stale uninstalled row requested selection.
        app.handle_optional_download_start("atkinson", true, StartOutcome::AlreadyInstalled, &ctx);
        assert_eq!(app.settings.font.family, "atkinson");
        assert_eq!(app.font_label, "Atkinson Hyperlegible");
        assert!(app.pending_font_select.is_none());
        let expected = fonts::resolve(
            &crate::settings::FontSettings {
                family: "atkinson".into(),
                ..Default::default()
            },
            &app.data_dir,
        );
        assert_eq!(
            face_signature(&app.epub_style.body, "Hamburgefonstiv"),
            face_signature(&expected.body, "Hamburgefonstiv")
        );
        assert!(app
            .font_status
            .as_deref()
            .is_some_and(|s| s.contains("already installed and has been applied")));
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn failed_optional_download_leaves_current_font_settings_and_book_intact() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "optional-failure");
        let before_settings = app.settings.clone();
        let before_font = app.font_label.clone();
        let before_doc = app.doc.clone().unwrap();
        let before_sig = face_signature(&app.epub_style.body, "Hamburgefonstiv");
        app.show_text_settings = true;
        app.start_optional_font_download_with(
            "lora",
            true,
            OptionalFixtureTransport::new("lora", Some(1), Duration::ZERO),
            &ctx,
        );
        let done = pump_optional_download(&ctx, &mut app, |app| {
            !app.font_downloads.is_active()
                && app
                    .font_status
                    .as_deref()
                    .is_some_and(|s| s.contains("Could not download"))
        });
        assert!(done, "tampered download must fail and report it");
        assert!(!fonts::is_installed(&app.data_dir, "lora"));
        assert!(!app
            .data_dir
            .join("fonts")
            .join("optional")
            .join("lora")
            .exists());
        assert_eq!(
            app.settings.font.family, "serif",
            "failed download must not select the family"
        );
        assert_eq!(app.settings.font, before_settings.font);
        assert_eq!(app.font_label, before_font);
        assert!(
            Arc::ptr_eq(&before_doc, app.doc.as_ref().unwrap()),
            "failed download must not reload or reflow the book"
        );
        assert_eq!(
            face_signature(&app.epub_style.body, "Hamburgefonstiv"),
            before_sig
        );
        assert!(app.pending_font_select.is_none());
        assert!(app.tracked_font_download.is_none());
        let status = app.font_status.clone().unwrap_or_default();
        assert!(
            status.contains("Could not download Lora") && status.contains("integrity check"),
            "unexpected failure status: {status}"
        );
        assert!(
            app.text_status
                .as_deref()
                .is_some_and(|s| s.contains("Could not download Lora")),
            "compact popup should show the failure"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn removing_selected_downloaded_font_falls_back_to_serif_and_reflows() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "optional-remove");
        // Install and select Atkinson through the public race-safe path.
        let assets: Vec<Vec<u8>> = crate::fonts::FACE_ROLES
            .iter()
            .map(|role| {
                std::fs::read(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join(format!("assets/fonts/atkinson/{role}.deflate")),
                )
                .unwrap()
            })
            .collect();
        fonts::store_optional_family(&app.data_dir, "atkinson", &assets).unwrap();
        app.handle_optional_download_start("atkinson", true, StartOutcome::AlreadyInstalled, &ctx);
        assert_eq!(app.settings.font.family, "atkinson");
        assert_eq!(app.font_label, "Atkinson Hyperlegible");
        app.show_text_settings = true;

        let outcome = crate::prefs_ui::PrefsOutcome {
            action: Some(PrefsAction::RemoveOptionalFont("atkinson".into())),
            ..Default::default()
        };
        app.handle_prefs_actions(&outcome, &ctx);
        assert!(!fonts::is_installed(&app.data_dir, "atkinson"));
        assert!(!app
            .data_dir
            .join("fonts")
            .join("optional")
            .join("atkinson")
            .exists());
        assert_eq!(
            app.settings.font.family, "serif",
            "removing the active optional font falls back to serif"
        );
        assert_eq!(app.font_label, "Serif");
        assert!(app.doc.is_some(), "EPUB remains open after fallback reflow");
        let generic = fonts::resolve(&crate::settings::FontSettings::default(), &app.data_dir);
        assert_eq!(
            face_signature(&app.epub_style.body, "Hamburgefonstiv"),
            face_signature(&generic.body, "Hamburgefonstiv")
        );
        assert!(app.font_status.as_deref().is_some_and(
            |s| s.contains("Removed downloaded Atkinson Hyperlegible. Switched back to Serif.")
        ));
        assert!(app
            .text_status
            .as_deref()
            .is_some_and(|s| s.contains("Removed Atkinson Hyperlegible")));
        assert!(
            app.settings_dirty,
            "the fallback selection must be persisted by the app"
        );

        // Removing a downloaded but unselected font leaves the current font alone.
        fonts::store_optional_family(&app.data_dir, "atkinson", &assets).unwrap();
        app.settings.font.family = "sans".into();
        let before_sig = face_signature(&app.epub_style.body, "Hamburgefonstiv");
        app.handle_prefs_actions(&outcome, &ctx);
        assert!(!fonts::is_installed(&app.data_dir, "atkinson"));
        assert_eq!(app.settings.font.family, "sans");
        assert_eq!(
            app.font_label, "Serif",
            "font_label only refreshes on reflow; unselected removal must not reflow"
        );
        assert_eq!(
            face_signature(&app.epub_style.body, "Hamburgefonstiv"),
            before_sig
        );
        assert!(app
            .font_status
            .as_deref()
            .is_some_and(|s| s.contains("Removed downloaded font: Atkinson Hyperlegible.")));
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    // -- mouse text selection, copy, pan gestures and persistent highlights --

    fn headless_frame_mods(
        ctx: &egui::Context,
        app: &mut Ketab,
        events: Vec<egui::Event>,
        time: f64,
        modifiers: egui::Modifiers,
    ) -> egui::FullOutput {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1440.0, 803.0),
            )),
            time: Some(time),
            events,
            modifiers,
            ..Default::default()
        };
        ctx.run(raw, |ctx| app.ui_frame(ctx))
    }

    fn pdf_word_screen_center(app: &Ketab, index: usize) -> egui::Pos2 {
        let doc = app.doc.as_ref().expect("open doc");
        let page = app.page;
        let (pw, ph) = doc.page_size(page);
        let words = doc.pdf_words(page);
        let r = words[index].rects[0];
        let screen = if app.is_scroll() {
            app.scroll_page_rect(page, app.view_rect, 1.0)
        } else {
            app.page_screen_rect(app.view_rect, 1.0)
        };
        let fx = (r[0] + r[2]) * 0.5 / pw;
        let fy = (r[1] + r[3]) * 0.5 / ph;
        egui::pos2(
            screen.min.x + fx * screen.width(),
            screen.min.y + fy * screen.height(),
        )
    }

    /// Drive a real primary-button drag through ui_frame, returning every
    /// frame's output so clipboard traffic can be audited.
    fn headless_drag_outputs(
        ctx: &egui::Context,
        app: &mut Ketab,
        from: egui::Pos2,
        to: egui::Pos2,
        modifiers: egui::Modifiers,
        mut time: f64,
    ) -> (f64, Vec<egui::FullOutput>) {
        let mut outputs = Vec::new();
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers,
        };
        outputs.push(headless_frame_mods(
            ctx,
            app,
            vec![egui::Event::PointerMoved(from)],
            time,
            modifiers,
        ));
        time += 0.04;
        outputs.push(headless_frame_mods(
            ctx,
            app,
            vec![button(from, true)],
            time,
            modifiers,
        ));
        time += 0.04;
        for step in 1..=6 {
            let t = step as f32 / 6.0;
            let pos = from + (to - from) * t;
            outputs.push(headless_frame_mods(
                ctx,
                app,
                vec![egui::Event::PointerMoved(pos)],
                time,
                modifiers,
            ));
            time += 0.035;
        }
        outputs.push(headless_frame_mods(
            ctx,
            app,
            vec![button(to, false)],
            time,
            modifiers,
        ));
        time += 0.04;
        outputs.push(headless_frame_mods(
            ctx,
            app,
            vec![],
            time,
            Default::default(),
        ));
        time += 0.06;
        (time, outputs)
    }

    fn copied_texts(outputs: &[egui::FullOutput]) -> Vec<String> {
        outputs
            .iter()
            .flat_map(|o| o.platform_output.commands.iter())
            .filter_map(|c| match c {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn output_has_fill(output: &egui::FullOutput, wanted: egui::Color32) -> bool {
        fn scan(shape: &egui::Shape, wanted: egui::Color32) -> bool {
            match shape {
                egui::Shape::Rect(r) => r.fill == wanted,
                egui::Shape::Vec(shapes) => shapes.iter().any(|s| scan(s, wanted)),
                _ => false,
            }
        }
        output.shapes.iter().any(|c| scan(&c.shape, wanted))
    }

    fn rtl_book_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rtl.epub")
    }

    /// Screen centre of the first laid-out piece of canonical word `canon`
    /// inside a painted EPUB pane (fixed page, grid cell or Flow column).
    fn epub_canon_center(app: &Ketab, pane: &PagePane, canon: u32) -> egui::Pos2 {
        let doc = app.doc.as_ref().expect("open doc");
        let boxes = doc.epub_text_boxes(pane.page);
        let b = boxes.iter().find(|b| b.canon == canon).unwrap_or_else(|| {
            panic!(
                "canonical word {canon} not laid out in pane {:?}",
                pane.page
            )
        });
        let (cw, ch) = doc.page_size(pane.page);
        let r = b.rect;
        pane.screen.min
            + egui::vec2(
                (r[0] + r[2]) * 0.5 / cw * pane.screen.width(),
                (r[1] + r[3]) * 0.5 / ch * pane.screen.height(),
            )
    }

    fn single_pane(app: &Ketab) -> PagePane {
        PagePane {
            page: app.page,
            screen: app.page_screen_rect(app.view_rect, 1.0),
            clip: app.view_rect,
            zoom: app.zoom,
            selected: false,
        }
    }

    fn grid_pane(app: &Ketab, idx: usize) -> PagePane {
        let grid = app.last_grid.as_ref().expect("multi-page grid laid out");
        let cell = grid.cells[idx];
        let page = grid.batch_start + idx;
        let (pw, ph) = app.doc.as_ref().unwrap().page_size(page);
        let zoom = app.pane_effective_zoom(idx);
        let center = if app.pane_center[idx] == egui::Vec2::ZERO {
            egui::vec2(pw * 0.5, ph * 0.5)
        } else {
            app.pane_center[idx]
        };
        let screen = egui::Rect::from_min_size(
            egui::pos2(
                cell.center().x - center.x * zoom,
                cell.center().y - center.y * zoom,
            ),
            egui::vec2(pw * zoom, ph * zoom),
        );
        PagePane {
            page,
            screen,
            clip: cell,
            zoom,
            selected: page == app.page,
        }
    }

    #[test]
    fn pdf_drag_selects_by_default_copies_only_on_request_and_preserves_word_order() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(sample_path()), "pdf-select-copy");
        let mut t = 1.0;
        for _ in 0..4 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        // PDFs now open at true 100%; bring the first line into view without changing zoom.
        let (pw, ph) = app.page_size();
        app.center = egui::vec2(pw * 0.5, ph * 0.15);
        headless_frame(&ctx, &mut app, vec![], t);
        t += 0.05;
        let words = app.doc.as_ref().unwrap().pdf_words(0);
        assert_eq!(
            words
                .iter()
                .map(|w| w.text.as_str())
                .take(6)
                .collect::<Vec<_>>(),
            vec!["Ketab", "test", "fixture", "-", "page", "one"]
        );
        let from = pdf_word_screen_center(&app, 0);
        let to = pdf_word_screen_center(&app, 5);
        let (next, outputs) =
            headless_drag_outputs(&ctx, &mut app, from, to, egui::Modifiers::default(), t);
        t = next;
        assert!(
            copied_texts(&outputs).is_empty(),
            "merely selecting must never touch the clipboard"
        );
        let sel = app
            .selection
            .clone()
            .expect("default primary drag on PDF text selects it");
        assert_eq!(sel.text(), "Ketab test fixture - page one");
        assert!(!app.pan_mode && app.selection_drag.is_none());
        match &sel {
            Selection::Pdf(p) => {
                assert_eq!((p.start_word, p.end_word), (0, 5));
                assert_eq!(
                    p.rects.len(),
                    1,
                    "one line selection is one continuous normalized wash"
                );
                assert!(
                    p.rects[0].iter().all(|v| (0.0..=1.0).contains(v)),
                    "{:?}",
                    p.rects
                );
            }
            other => panic!("expected a PDF selection, got {other:?}"),
        }
        // The painted selection exists in the actual frame, in the distinct selection ink.
        let colors = app.active_colors();
        let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
        t += 0.05;
        assert!(output_has_fill(
            &frame,
            highlighter::selection_color(&colors)
        ));
        assert!(
            app.annotations.highlights(&app.doc_key).is_empty(),
            "selecting does not create highlights"
        );

        // Ctrl+C is the explicit copy request and emits exactly the clean text.
        let ctrl = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        let key = |pressed| egui::Event::Key {
            key: egui::Key::C,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: ctrl,
        };
        let outputs = vec![
            headless_frame_mods(&ctx, &mut app, vec![key(true)], t, ctrl),
            headless_frame_mods(&ctx, &mut app, vec![key(false)], t + 0.03, ctrl),
            headless_frame_mods(&ctx, &mut app, vec![], t + 0.06, Default::default()),
        ];
        assert_eq!(
            copied_texts(&outputs),
            vec!["Ketab test fixture - page one".to_string()]
        );

        // Backwards drag yields the same logical order, not reversed text.
        let outputs = headless_drag_outputs(
            &ctx,
            &mut app,
            to,
            from,
            egui::Modifiers::default(),
            t + 0.1,
        );
        t = outputs.0;
        assert_eq!(
            app.selection.as_ref().map(|s| s.text()),
            Some("Ketab test fixture - page one")
        );
        assert!(
            copied_texts(&outputs.1).is_empty(),
            "second drag did not copy"
        );

        // Escape clears the selection; a later Ctrl+C has nothing to copy.
        let esc = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        headless_frame_mods(&ctx, &mut app, vec![esc], t, Default::default());
        t += 0.04;
        assert!(app.selection.is_none());
        let outputs = vec![headless_frame_mods(
            &ctx,
            &mut app,
            vec![key(true)],
            t,
            ctrl,
        )];
        assert!(
            copied_texts(&outputs).is_empty(),
            "Ctrl+C with no selection must not overwrite the clipboard"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn selection_works_in_scroll_mode_and_joins_wrapped_lines_coherently() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(sample_path()), "pdf-select-scroll");
        let mut t = 1.0;
        for _ in 0..4 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        app.set_view_mode(true, &ctx);
        for _ in 0..3 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        assert!(app.is_scroll());
        let from = pdf_word_screen_center(&app, 3);
        let to = pdf_word_screen_center(&app, 5);
        let _ = headless_drag_outputs(&ctx, &mut app, from, to, egui::Modifiers::default(), t);
        let sel = app
            .selection
            .clone()
            .expect("scroll-mode drag selects PDF text");
        assert_eq!(sel.text(), "- page one");

        // Synthetic wrapped lines: dehyphenate lowercase continuations only.
        let word = |line, text: &str| crate::pdf::PdfWord {
            line,
            text: text.into(),
            rects: vec![[0.1, 0.1, 0.2, 0.2]],
        };
        let wrapped = vec![
            word(0, "The"),
            word(0, "exam-"),
            word(1, "ple"),
            word(1, "is"),
            word(1, "clear."),
        ];
        assert_eq!(pdf_selection_text(&wrapped, 0, 4), "The example is clear.");
        assert_eq!(pdf_selection_text(&wrapped, 1, 2), "example");
        let dashed = vec![
            word(0, "A"),
            word(0, "1970-"),
            word(1, "80"),
            word(1, "range"),
        ];
        assert_eq!(
            pdf_selection_text(&dashed, 0, 3),
            "A 1970- 80 range",
            "numeric ranges keep their dash and space"
        );
        assert!(pdf_selection_text(&wrapped, 3, 99).is_empty());
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn pan_toggle_and_ctrl_drag_move_the_page_while_default_drag_still_selects() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(sample_path()), "pdf-pan-gesture");
        let mut t = 1.0;
        for _ in 0..4 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        app.apply_zoom_field(1.5, app.view_rect, &ctx);
        let (pw, ph) = app.page_size();
        // Bring the top of the magnified page back into view so real pointer
        // coordinates land on its first line.
        app.center = egui::vec2(pw * 0.35, ph * 0.15);
        headless_frame(&ctx, &mut app, vec![], t);
        t += 0.05;
        let view = app.view_rect;
        let from = pdf_word_screen_center(&app, 1);
        let to = from + egui::vec2(72.0, 24.0);
        assert!(view.contains(to));

        // Default: over actual text, the drag selects and leaves the page placed.
        let center0 = app.center;
        let (next, _) =
            headless_drag_outputs(&ctx, &mut app, from, to, egui::Modifiers::default(), t);
        t = next;
        assert!(app.selection.is_some());
        assert_eq!(app.center, center0, "selecting must not pan the page");

        // Explicit Pan mode: the same drag moves the page and selects nothing.
        app.clear_selection();
        app.pan_mode = true;
        let center1 = app.center;
        let (next, _) =
            headless_drag_outputs(&ctx, &mut app, from, to, egui::Modifiers::default(), t);
        t = next;
        assert!(
            app.selection.is_none(),
            "Pan mode suppresses text selection"
        );
        assert!(
            app.center.x < center1.x - 10.0 && app.center.y < center1.y - 1.0,
            "drag moved the page: {:?} -> {:?}",
            center1,
            app.center
        );
        assert_eq!(app.fit, Fit::Free);

        // Back in Select mode, merely holding Ctrl gives the same temporary pan without changing the setting.
        app.pan_mode = false;
        app.center = center1;
        let ctrl = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        let (next, _) = headless_drag_outputs(&ctx, &mut app, from, to, ctrl, t);
        t = next;
        assert!(
            app.selection.is_none(),
            "Ctrl+drag pans instead of selecting"
        );
        assert!(
            app.center.x < center1.x - 10.0,
            "Ctrl+drag moved horizontally: {:?}",
            app.center
        );
        assert!(
            !app.pan_mode,
            "holding Ctrl is temporary and restores Select mode on release"
        );

        // P and H toggle the real persisted-mode buttons/palette from the keyboard.
        let key = |key, pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Default::default(),
        };
        headless_frame(&ctx, &mut app, vec![key(egui::Key::P, true)], t);
        t += 0.04;
        headless_frame(&ctx, &mut app, vec![key(egui::Key::P, false)], t);
        t += 0.04;
        assert!(app.pan_mode, "P switches to Pan mode");
        assert!(app.message.contains("Pan mode"));
        headless_frame(&ctx, &mut app, vec![key(egui::Key::H, true)], t);
        t += 0.04;
        headless_frame(&ctx, &mut app, vec![key(egui::Key::H, false)], t);
        t += 0.04;
        assert!(app.show_highlighter, "H opens the highlighter palette");
        let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
        assert!(!text_centers(&frame, "Highlighter").is_empty());
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn custom_colour_highlights_persist_across_zoom_modes_and_restart() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(sample_path()), "pdf-highlights-all-modes");
        let dir = app.data_dir.clone();
        let mut t = 1.0;
        for _ in 0..4 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        let (pw, ph) = app.page_size();
        app.center = egui::vec2(pw * 0.5, ph * 0.15);
        headless_frame(&ctx, &mut app, vec![], t);
        t += 0.05;
        let yellow = highlighter::PRESET_COLORS[0];
        let custom = [17, 190, 128];
        let source = "Ketab test fixture - page one";
        // Use the real mouse selection path to anchor the first highlight.
        let from = pdf_word_screen_center(&app, 0);
        let to = pdf_word_screen_center(&app, 5);
        let (next, _) =
            headless_drag_outputs(&ctx, &mut app, from, to, egui::Modifiers::default(), t);
        t = next;
        assert_eq!(app.selection.as_ref().unwrap().text(), source);
        let id = app
            .apply_highlight_color(yellow)
            .expect("selection becomes a highlight");
        let first_anchor = app.anchor_from_selection().unwrap();
        assert_eq!(app.annotations.highlights(&app.doc_key).len(), 1);
        // Drawing the same range again recolours instead of stacking.
        assert_eq!(app.apply_highlight_color(custom), Some(id));
        assert_eq!(app.annotations.highlights(&app.doc_key).len(), 1);
        assert_eq!(app.annotations.highlights(&app.doc_key)[0].color, custom);
        let colors = app.active_colors();
        let wash = highlighter::wash_color(custom, &colors);
        let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
        assert!(
            output_has_fill(&frame, wash),
            "single-page view paints the persistent wash"
        );
        assert_eq!(
            app.highlighter.active(),
            custom,
            "the applied ink becomes the active swatch"
        );

        // Point hit testing finds the topmost highlight beneath the real page geometry.
        let point = pdf_word_screen_center(&app, 2);
        let pane = app
            .pane_for_screen_point(app.view_rect, point, 1.0)
            .unwrap();
        assert_eq!(
            app.user_highlight_at(app.doc.as_ref().unwrap(), &pane, point),
            Some(id)
        );

        // The same anchor stays painted after zooming.
        app.apply_zoom_field(1.4, app.view_rect, &ctx);
        let (pw, ph) = app.page_size();
        app.center = egui::vec2(pw * 0.5, ph * 0.15);
        let frame = headless_frame_mods(&ctx, &mut app, vec![], t + 0.05, Default::default());
        assert!(
            output_has_fill(&frame, wash),
            "highlight follows zoom without re-creation"
        );
        t += 0.12;

        // Scroll mode and multi-page mode both paint it.
        app.set_view_mode(true, &ctx);
        for _ in 0..3 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        assert!(app.is_scroll());
        let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
        assert!(
            output_has_fill(&frame, wash),
            "scroll view paints the same highlight"
        );
        app.set_view_mode(false, &ctx);
        app.set_pages_per_view(2, &ctx);
        for _ in 0..3 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        assert!(app.is_multi());
        let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
        assert!(
            output_has_fill(&frame, wash),
            "multi-page grid paints the highlight on its page"
        );

        // Persisted immediately in annotations.json, independent of the optional library.
        let reloaded = AnnotationStore::load_from(&dir.join("annotations.json"));
        assert_eq!(
            reloaded.highlights(&app.doc_key),
            app.annotations.highlights(&app.doc_key)
        );
        assert_eq!(reloaded.highlights(&app.doc_key)[0].color, custom);
        assert!(
            app.library.is_none(),
            "highlights do not require enabling the library"
        );
        let saved = app.annotations.highlights(&app.doc_key)[0].anchor.clone();
        assert_eq!(saved, first_anchor, "recolour kept the original anchor");
        match &saved {
            HighlightAnchor::Pdf { rects } => {
                assert_eq!(rects.len(), 1);
                assert_eq!(rects[0].page, 0);
                assert!(rects[0].x0 < rects[0].x1 && rects[0].y0 < rects[0].y1);
            }
            other => panic!("expected PDF anchor, got {other:?}"),
        }

        // Reopen a fresh reader from the same data folder: the wash returns without selecting again.
        drop(app);
        let mut reopened =
            Ketab::with_settings_and_dir(Some(sample_path()), AppSettings::default(), dir.clone());
        let mut shown = false;
        for _ in 0..5 {
            let (pw, ph) = reopened.page_size();
            reopened.center = egui::vec2(pw * 0.5, ph * 0.15);
            let frame = headless_frame_mods(&ctx, &mut reopened, vec![], t, Default::default());
            t += 0.05;
            if output_has_fill(
                &frame,
                highlighter::wash_color(custom, &reopened.active_colors()),
            ) {
                shown = true;
                break;
            }
        }
        assert!(shown, "highlight persists across app restart");
        let id = reopened.annotations.highlights(&reopened.doc_key)[0].id;
        reopened.recolor_highlight(id, [90, 120, 255]);
        assert_eq!(
            reopened.annotations.highlights(&reopened.doc_key)[0].color,
            [90, 120, 255]
        );
        assert_eq!(
            AnnotationStore::load_from(&dir.join("annotations.json")).highlights(&reopened.doc_key)
                [0]
            .color,
            [90, 120, 255]
        );
        reopened.remove_highlight(id);
        assert!(reopened
            .annotations
            .highlights(&reopened.doc_key)
            .is_empty());
        assert!(AnnotationStore::load_from(&dir.join("annotations.json"))
            .highlights(&reopened.doc_key)
            .is_empty());
        let after = headless_frame_mods(&ctx, &mut reopened, vec![], t + 0.05, Default::default());
        assert!(!output_has_fill(
            &after,
            highlighter::wash_color(custom, &reopened.active_colors())
        ));
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_books_from_a_custom_category_shelves_them_there_and_in_all_across_reload() {
        use crate::library::LibraryFilter;
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(None, "library-add-category");
        app.enable_library();
        let dir = app.data_dir.clone();
        {
            let lib = app.library.as_mut().expect("library enabled");
            lib.add_category("My Shelf").unwrap();
            lib.save().unwrap();
        }
        let first = dir.join("first.epub");
        let second = dir.join("second.pdf");
        let third = dir.join("third.epub");
        std::fs::copy(book_path(), &first).unwrap();
        std::fs::copy(sample_path(), &second).unwrap();
        std::fs::copy(book_path(), &third).unwrap();

        // Real UI frames: open the custom category through the sidebar row.
        let mut t = 1.0;
        for _ in 0..3 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        let output = headless_frame_out(&ctx, &mut app, vec![], t);
        t += 0.05;
        let shelf_pos = *text_centers(&output, "My Shelf")
            .first()
            .expect("the custom category row must be rendered in the real sidebar");
        t = headless_click(&ctx, &mut app, shelf_pos, t);
        assert_eq!(
            app.library_ui.active_category(),
            Some("My Shelf"),
            "clicking the real sidebar row must open the custom category"
        );

        // The toolbar's + Add books emits LibraryAction::AddBooks; after the
        // native picker returns its paths the host calls this exact method.
        // (The Windows file dialog itself cannot be driven headlessly.)
        app.add_library_paths(&[first.clone(), second.clone()]);
        let (first_id, second_id) = {
            let lib = app.library.as_ref().unwrap();
            assert_eq!(lib.data.books.len(), 2);
            let first_id = lib.find_by_path(&first).unwrap().id.clone();
            let second_id = lib.find_by_path(&second).unwrap().id.clone();
            for id in [&first_id, &second_id] {
                assert_eq!(
                    lib.find(id).unwrap().categories,
                    vec!["My Shelf".to_string()]
                );
            }
            let all: Vec<String> = lib
                .visible_books(&LibraryFilter::All, "")
                .into_iter()
                .map(|i| lib.data.books[i].id.clone())
                .collect();
            let shelf: Vec<String> = lib
                .visible_books(&LibraryFilter::Category("My Shelf".into()), "")
                .into_iter()
                .map(|i| lib.data.books[i].id.clone())
                .collect();
            assert_eq!(all.len(), 2);
            assert_eq!(
                shelf, all,
                "both new books are in the active category and in All"
            );
            assert_eq!(lib.count_for(&LibraryFilter::All), 2);
            assert_eq!(
                lib.count_for(&LibraryFilter::Category("My Shelf".into())),
                2
            );
            assert!(
                !lib.is_dirty(),
                "adding from the library saves the catalogue"
            );
            (first_id, second_id)
        };

        // The next real frame shows the category with its books, not its empty
        // state, and the catalogue on disk contains the memberships.
        let output = headless_frame_out(&ctx, &mut app, vec![], t);
        assert!(
            text_centers(&output, "“My Shelf” is empty").is_empty(),
            "the category must no longer show its empty state"
        );
        let reloaded = Library::load_from(&dir);
        assert_eq!(reloaded.data.categories, vec!["My Shelf".to_string()]);
        assert_eq!(reloaded.data.books.len(), 2);
        for id in [&first_id, &second_id] {
            assert_eq!(
                reloaded.find(id).unwrap().categories,
                vec!["My Shelf".to_string()]
            );
        }
        assert_eq!(reloaded.count_for(&LibraryFilter::All), 2);
        assert_eq!(
            reloaded.count_for(&LibraryFilter::Category("My Shelf".into())),
            2
        );

        // Re-adding the same files from inside the category keeps one record
        // and one membership per book.
        app.add_library_paths(&[first.clone(), first.clone(), second.clone()]);
        {
            let lib = app.library.as_ref().unwrap();
            assert_eq!(lib.data.books.len(), 2);
            for id in [&first_id, &second_id] {
                assert_eq!(
                    lib.find(id).unwrap().categories,
                    vec!["My Shelf".to_string()]
                );
            }
            assert_eq!(
                lib.count_for(&LibraryFilter::Category("My Shelf".into())),
                2
            );
        }

        // Back in a built-in view (a real click on All), adding a third book
        // leaves it uncategorised: it is only in All, as before the fix.
        t += 0.05;
        let output = headless_frame_out(&ctx, &mut app, vec![], t);
        t += 0.05;
        let all_pos = *text_centers(&output, "All")
            .first()
            .expect("the All row must be rendered in the real sidebar");
        let _ = headless_click(&ctx, &mut app, all_pos, t);
        assert_eq!(
            app.library_ui.active_category(),
            None,
            "All is a built-in view"
        );
        app.add_library_paths(&[third.clone()]);
        {
            let lib = app.library.as_ref().unwrap();
            assert_eq!(lib.data.books.len(), 3);
            let third_id = lib.find_by_path(&third).unwrap().id.clone();
            assert!(
                lib.find(&third_id).unwrap().categories.is_empty(),
                "adding from All keeps the book out of custom categories"
            );
            assert_eq!(lib.count_for(&LibraryFilter::All), 3);
            assert_eq!(
                lib.count_for(&LibraryFilter::Category("My Shelf".into())),
                2
            );
        }
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    // -- Per-PDF single-page zoom memory (issue 6) --------------------------

    fn pdf_screen() -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1440.0, 803.0))
    }

    fn pump_frames(
        ctx: &egui::Context,
        app: &mut Ketab,
        screen: egui::Rect,
        mut time: f64,
        count: usize,
    ) -> f64 {
        for _ in 0..count {
            headless_frame_in(ctx, app, screen, vec![], time);
            time += 0.05;
        }
        time
    }

    #[test]
    fn pdf_first_open_is_actual_100_percent_top_aligned_and_resize_never_refits() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(sample_path()), "pdf-zoom-first");
        app.fit_window = false;
        assert!(app.doc.is_some(), "sample.pdf must open");
        assert!(
            app.doc
                .as_ref()
                .is_some_and(|d| d.kind == crate::book::Kind::Pdf),
            "sample.pdf must open as a PDF"
        );
        let (pw, ph) = app.page_size_of(app.page);
        // `open_path_inner` itself must choose fixed 100%, before any frame.
        assert_eq!(
            app.fit,
            Fit::Free,
            "a new PDF opens as a fixed zoom, never fit-to-window"
        );
        assert!(
            (app.zoom - 1.0).abs() < 1e-6,
            "a new PDF opens at actual 100%, got {}",
            app.zoom
        );
        assert_eq!(
            app.center,
            egui::vec2(pw * 0.5, ph * 0.5),
            "before layout the page starts centred"
        );

        // Real egui frames at a typical window: the first `apply_fit` must not run.
        let screen = pdf_screen();
        let t = pump_frames(&ctx, &mut app, screen, 1.0, 4);
        assert!(
            app.view_rect.width() > 200.0 && app.view_rect.height() > 200.0,
            "viewer really laid out: {:?}",
            app.view_rect
        );
        let fit_page =
            ((app.view_rect.width() - 12.0) / pw).min((app.view_rect.height() - 12.0) / ph);
        assert!(
            fit_page < 0.9,
            "fixture must be larger than the viewport at 100% for this test: fit {fit_page}"
        );
        assert_eq!(app.fit, Fit::Free);
        assert!(
            (app.zoom - 1.0).abs() < 1e-6,
            "the first viewer frame must not auto-fit a PDF: zoom {}",
            app.zoom
        );
        // A portrait PDF is taller than the viewer at 100%: show its top with
        // a small breathing margin rather than centring the middle of the page.
        let vis_w = app.view_rect.width();
        let vis_h = app.view_rect.height();
        let expected = egui::vec2(
            if pw <= vis_w {
                pw * 0.5
            } else {
                (vis_w * 0.5 - 10.0).max(0.0)
            },
            if ph <= vis_h {
                ph * 0.5
            } else {
                (vis_h * 0.5 - 10.0).max(0.0)
            },
        );
        assert!(
            (app.center.x - expected.x).abs() < 1e-3 && (app.center.y - expected.y).abs() < 1e-3,
            "first frame aligns a tall page to the top: {:?} vs {:?}",
            app.center,
            expected
        );
        let screen_rect_for = |app: &Ketab| app.page_screen_rect(app.view_rect, 1.0);
        let page_rect = screen_rect_for(&app);
        assert!(
            (page_rect.min.y - (app.view_rect.min.y + 10.0)).abs() < 0.01,
            "page top sits 10pt below the viewer top: {:?} in {:?}",
            page_rect,
            app.view_rect
        );
        assert!(
            page_rect.min.x >= app.view_rect.min.x,
            "wide/tall page does not start off the left edge"
        );
        let first_line_y = page_rect.min.y + (61.0 / ph) * page_rect.height();
        assert!(
            first_line_y > app.view_rect.min.y + 20.0,
            "the first line is visible on open: {first_line_y} vs {:?}",
            app.view_rect
        );

        // Resizing the window (larger, then much smaller) never refits the fixed 100%.
        let mut t = t;
        for size in [egui::vec2(1900.0, 1100.0), egui::vec2(820.0, 560.0)] {
            let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), size);
            t = pump_frames(&ctx, &mut app, screen, t, 3);
            assert_eq!(app.fit, Fit::Free);
            assert!(
                (app.zoom - 1.0).abs() < 1e-6,
                "resize to {size:?} must not refit away from 100%: zoom {}",
                app.zoom
            );
            assert_eq!(
                app.center, expected,
                "fixed 100% page keeps its position after resize to {size:?}"
            );
        }
        assert!(
            app.view_state.zoom(&app.doc_key).is_none(),
            "merely opening and resizing never remembers a zoom"
        );
        assert!(!app.pdf_zoom_dirty);
        let store_path = app.data_dir.join(crate::view_state::FILE_NAME);
        assert!(
            !store_path.exists(),
            "no view-state file is created until the reader zooms"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn pdf_remembered_zoom_survives_document_switch_and_app_restart() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let data = temp_data_dir("pdf-zoom-restart");
        let books = temp_data_dir("pdf-zoom-books");
        let second = books.join("second.pdf");
        std::fs::copy(sample_path(), &second).unwrap();
        let store_path = data.join(crate::view_state::FILE_NAME);
        let screen = pdf_screen();
        let sample_key = annotations_key(&sample_path());
        let second_key = annotations_key(&second);
        let epub_key = annotations_key(&book_path());
        assert_ne!(sample_key, second_key, "two paths are two documents");

        {
            let mut app = Ketab::with_settings_and_dir(
                Some(sample_path()),
                AppSettings::default(),
                data.clone(),
            );
            app.fit_window = false;
            let mut t = pump_frames(&ctx, &mut app, screen, 1.0, 3);
            assert!(
                app.doc
                    .as_ref()
                    .is_some_and(|d| d.kind == crate::book::Kind::Pdf),
                "sample.pdf must open as a PDF"
            );
            assert_eq!(app.fit, Fit::Free);
            assert!((app.zoom - 1.0).abs() < 1e-6, "first visit is 100%");

            // Editable zoom field: 100% -> 175%, a fixed zoom.
            app.apply_zoom_field(1.75, app.view_rect, &ctx);
            assert!((app.zoom - 1.75).abs() < 1e-6);
            assert_eq!(app.fit, Fit::Free);
            assert_eq!(
                app.view_state.zoom(&sample_key),
                Some(1.75),
                "the change is recorded in memory at once"
            );
            assert_eq!(app.doc_key, sample_key);
            assert!(app.pdf_zoom_dirty);
            assert!(
                !store_path.exists(),
                "the disk write waits for the debounce/hand-off"
            );

            // The debounce elapsing writes the tiny JSON file, not settings.
            app.maybe_flush_debounced(Instant::now() + Duration::from_millis(450));
            assert!(!app.pdf_zoom_dirty);
            assert!(
                store_path.is_file(),
                "view_state.json is written once the quiet period expires"
            );
            assert!(
                !app.data_dir.join("settings.json").exists(),
                "zoom must not pollute global settings"
            );
            let raw: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&store_path).unwrap()).unwrap();
            assert_eq!(raw["version"], 1);
            assert_eq!(
                raw["documents"].as_object().unwrap().len(),
                1,
                "one entry for one PDF: {raw}"
            );
            assert!(
                (raw["documents"][sample_key.as_str()]["zoom"]
                    .as_f64()
                    .unwrap()
                    - 1.75)
                    .abs()
                    < 1e-6,
                "{raw}"
            );
            assert_eq!(
                ViewState::load_from(&store_path).zoom(&sample_key),
                Some(1.75)
            );

            // Another document: EPUB keeps its existing fit-page first open.
            app.open_path(&book_path());
            assert!(
                app.doc
                    .as_ref()
                    .is_some_and(|d| d.kind == crate::book::Kind::Epub),
                "sample.epub must open as an EPUB"
            );
            assert_eq!(app.fit, Fit::Page, "EPUB still opens in fit-page mode");
            t = pump_frames(&ctx, &mut app, screen, t, 3);
            assert_eq!(
                app.fit,
                Fit::Page,
                "EPUB first open still auto-fits the page"
            );
            assert!(
                app.zoom < 0.95,
                "EPUB was fitted to the window, not forced to 100%: {}",
                app.zoom
            );
            // EPUB zooming is never remembered by the PDF zoom store.
            app.apply_zoom_field(1.6, app.view_rect, &ctx);
            assert!((app.zoom - 1.6).abs() < 1e-6);
            assert_eq!(app.view_state.zoom(&epub_key), None);
            assert!(
                !app.pdf_zoom_dirty,
                "EPUB zooming must not arm the PDF zoom write"
            );
            assert_eq!(
                ViewState::load_from(&store_path).zoom(&sample_key),
                Some(1.75),
                "EPUB visit leaves the PDF entry alone"
            );

            // Back to the first PDF: its remembered 175% comes back, fixed.
            app.open_path(&sample_path());
            assert_eq!(
                app.fit,
                Fit::Free,
                "a remembered PDF zoom restores as a fixed zoom"
            );
            assert!(
                (app.zoom - 1.75).abs() < 1e-6,
                "another book and back restores 175%, got {}",
                app.zoom
            );
            let (pw, ph) = app.page_size_of(app.page);
            assert_eq!(app.center, egui::vec2(pw * 0.5, ph * 0.5));
            t = pump_frames(&ctx, &mut app, screen, t, 3);
            assert!(
                (app.zoom - 1.75).abs() < 1e-6,
                "the first frame after restore must not auto-fit: {}",
                app.zoom
            );
            assert_eq!(app.fit, Fit::Free);
            let smaller = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(820.0, 560.0));
            t = pump_frames(&ctx, &mut app, smaller, t, 3);
            assert!(
                (app.zoom - 1.75).abs() < 1e-6,
                "resizing must not refit a restored fixed zoom: {}",
                app.zoom
            );
            assert_eq!(app.fit, Fit::Free);
            t = pump_frames(&ctx, &mut app, screen, t, 2);

            // A second, never-opened PDF starts at 100%; each document has its own value.
            app.open_path(&second);
            assert_eq!(app.doc_key, second_key);
            assert_eq!(app.fit, Fit::Free);
            assert!(
                (app.zoom - 1.0).abs() < 1e-6,
                "a different new PDF starts at 100%, got {}",
                app.zoom
            );
            assert_eq!(app.view_state.zoom(&second_key), None);
            t = pump_frames(&ctx, &mut app, screen, t, 2);
            assert!(
                (app.zoom - 1.0).abs() < 1e-6,
                "second PDF stays at 100% after layout"
            );
            // Toolbar + button path: scale_zoom(1.25) takes 100% -> 125%.
            app.scale_zoom(1.25, app.view_rect, &ctx);
            assert!(
                (app.zoom - 1.25).abs() < 1e-5,
                "zoom-in button takes 100% to 125%, got {}",
                app.zoom
            );
            assert_eq!(app.view_state.zoom(&second_key), Some(app.zoom));
            assert!(app.pdf_zoom_dirty);

            // Switching documents flushes the outgoing book's pending zoom.
            app.open_path(&sample_path());
            assert!(
                !app.pdf_zoom_dirty,
                "switching documents flushed the pending zoom"
            );
            let disk = ViewState::load_from(&store_path);
            assert_eq!(disk.zoom(&sample_key), Some(1.75), "first PDF keeps 175%");
            assert!(
                (disk.zoom(&second_key).unwrap() - 1.25).abs() < 1e-5,
                "second PDF's pending 125% reached disk on switch"
            );
            assert_eq!(disk.zoom(&epub_key), None);
            assert_eq!(disk.documents.len(), 2);
            assert!(
                (app.zoom - 1.75).abs() < 1e-6,
                "returning to the first PDF restores 175%: {}",
                app.zoom
            );
            let _ = t;
        } // Drop flushes any pending state; nothing is pending here.
        assert!(store_path.is_file());

        // "Restart": a brand-new app over the same data folder restores 175%.
        {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(1.0);
            let mut app = Ketab::with_settings_and_dir(
                Some(sample_path()),
                AppSettings::default(),
                data.clone(),
            );
            app.fit_window = false;
            assert_eq!(app.fit, Fit::Free);
            assert!(
                (app.zoom - 1.75).abs() < 1e-6,
                "fresh app restores the persisted 175%, got {}",
                app.zoom
            );
            let t = pump_frames(&ctx, &mut app, screen, 1.0, 3);
            assert!(
                (app.zoom - 1.75).abs() < 1e-6,
                "first frames after restart keep 175%: {}",
                app.zoom
            );
            assert_eq!(app.fit, Fit::Free);
            let bigger =
                egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1900.0, 1100.0));
            pump_frames(&ctx, &mut app, bigger, t, 2);
            assert!(
                (app.zoom - 1.75).abs() < 1e-6,
                "resizing after restart keeps 175%: {}",
                app.zoom
            );
            // Opening the second PDF again in the restarted app restores its own 125%.
            app.open_path(&second);
            assert!(
                (app.zoom - 1.25).abs() < 1e-5,
                "second PDF remembers its own 125%, got {}",
                app.zoom
            );
            assert_eq!(app.fit, Fit::Free);
        }

        // A fresh data folder behaves like a first-ever open: 100%, no store created.
        {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(1.0);
            let mut fresh = app_with(Some(sample_path()), "pdf-zoom-fresh");
            fresh.fit_window = false;
            assert_eq!(fresh.fit, Fit::Free);
            assert!((fresh.zoom - 1.0).abs() < 1e-6);
            pump_frames(&ctx, &mut fresh, pdf_screen(), 1.0, 2);
            assert!((fresh.zoom - 1.0).abs() < 1e-6);
            assert!(!fresh.data_dir.join(crate::view_state::FILE_NAME).exists());
            let _ = std::fs::remove_dir_all(&fresh.data_dir);
        }
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&books);
    }

    #[test]
    fn pdf_wheel_pinch_and_reset_in_real_frames_are_debounced_and_persisted() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let data = temp_data_dir("pdf-zoom-input");
        let store_path = data.join(crate::view_state::FILE_NAME);
        let screen = pdf_screen();

        let reset_value = {
            let mut app = Ketab::with_settings_and_dir(
                Some(sample_path()),
                AppSettings::default(),
                data.clone(),
            );
            app.fit_window = false;
            let mut t = pump_frames(&ctx, &mut app, screen, 1.0, 3);
            let key = app.doc_key.clone();
            let center = app.view_rect.center();
            assert!(
                (app.zoom - 1.0).abs() < 1e-6 && app.fit == Fit::Free,
                "fresh PDF starts at 100% fixed"
            );
            // Park the real pointer over the reading surface.
            headless_frame_in(
                &ctx,
                &mut app,
                screen,
                vec![egui::Event::PointerMoved(center)],
                t,
            );
            t += 0.05;

            // Real mouse wheel over the viewer zooms about the pointer.
            let before_wheel = app.zoom;
            headless_frame_in(
                &ctx,
                &mut app,
                screen,
                vec![egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, 40.0),
                    modifiers: egui::Modifiers::default(),
                }],
                t,
            );
            t += 0.05;
            let after_wheel = app.zoom;
            assert!(
                after_wheel > before_wheel * 1.05,
                "real wheel over the viewer must zoom in: {before_wheel} -> {after_wheel}"
            );
            assert!(after_wheel.is_finite() && after_wheel <= MAX_ZOOM);
            assert_eq!(app.fit, Fit::Free);
            assert_eq!(
                app.view_state.zoom(&key),
                Some(after_wheel),
                "wheel zoom is recorded in memory at once"
            );
            assert!(app.pdf_zoom_dirty);
            assert!(
                !store_path.exists(),
                "the wheel write is debounced, not synchronous"
            );

            // Simulate the quiet period expiring: the settled wheel zoom is written.
            app.maybe_flush_debounced(Instant::now() + Duration::from_millis(450));
            assert!(!app.pdf_zoom_dirty);
            assert_eq!(
                ViewState::load_from(&store_path).zoom(&key),
                Some(after_wheel)
            );

            // Real pinch gesture (egui zoom event) multiplies the current zoom.
            headless_frame_in(&ctx, &mut app, screen, vec![egui::Event::Zoom(1.2)], t);
            t += 0.05;
            let after_pinch = app.zoom;
            assert!(
                (after_pinch - after_wheel * 1.2).abs() < 1e-4,
                "pinch magnifies the PDF: {after_wheel} -> {after_pinch}"
            );
            assert_eq!(app.fit, Fit::Free);
            assert!(app.pdf_zoom_dirty, "the pinch change re-armed the debounce");
            assert_eq!(
                ViewState::load_from(&store_path).zoom(&key),
                Some(after_wheel),
                "the pending pinch value has not reached disk yet; the last settled value is kept"
            );
            app.maybe_flush_debounced(Instant::now() + Duration::from_millis(450));
            assert!(!app.pdf_zoom_dirty);
            assert_eq!(
                ViewState::load_from(&store_path).zoom(&key),
                Some(after_pinch),
                "pinch settles to disk after the quiet period"
            );

            // Real keyboard Reset (R): fit page, and remember the effective fitted percentage.
            let key_r = egui::Event::Key {
                key: egui::Key::R,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            };
            headless_frame_in(&ctx, &mut app, screen, vec![key_r], t);
            t += 0.05;
            assert_eq!(
                app.fit,
                Fit::Page,
                "R resets single-page viewing to fit page"
            );
            let (pw, ph) = app.page_size_of(app.page);
            let expected_fit = ((app.view_rect.width() - 12.0) / pw)
                .min((app.view_rect.height() - 12.0) / ph)
                .clamp(MIN_ZOOM, MAX_ZOOM);
            assert!(
                (app.zoom - expected_fit).abs() < 1e-4,
                "reset lands on the fitted percentage: {} vs {expected_fit}",
                app.zoom
            );
            assert!(
                app.zoom < 0.95,
                "the reset fit is visibly below 100% at this window size: {}",
                app.zoom
            );
            let reset_value = app.zoom;
            assert_eq!(
                app.view_state.zoom(&key),
                Some(reset_value),
                "explicit reset stores its effective percentage"
            );
            assert!(
                app.pdf_zoom_dirty,
                "reset is persisted through the same debounce"
            );
            app.maybe_flush_debounced(Instant::now() + Duration::from_millis(450));
            assert_eq!(
                ViewState::load_from(&store_path).zoom(&key),
                Some(reset_value)
            );

            // Resizing while auto-fit is active refits the live view (existing behaviour) ...
            let bigger =
                egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1900.0, 1100.0));
            t = pump_frames(&ctx, &mut app, bigger, t, 3);
            assert_eq!(app.fit, Fit::Page);
            assert!(
                (app.zoom - reset_value).abs() > 0.01,
                "resize under fit-page changed the live zoom: {reset_value} -> {}",
                app.zoom
            );
            // ... but window resizing never overwrites the remembered percentage.
            assert_eq!(
                app.view_state.zoom(&key),
                Some(reset_value),
                "window resizing must not overwrite the remembered zoom"
            );
            assert!(!app.pdf_zoom_dirty, "auto-fit resize never arms a write");
            assert_eq!(
                ViewState::load_from(&store_path).zoom(&key),
                Some(reset_value)
            );
            let _ = t;
            reset_value
        };

        // Reopening (app restart) restores the reset percentage as a fixed zoom,
        // not the larger value the resized window's auto-fit currently shows.
        let pending = {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(1.0);
            let mut app = Ketab::with_settings_and_dir(
                Some(sample_path()),
                AppSettings::default(),
                data.clone(),
            );
            app.fit_window = false;
            assert_eq!(
                app.fit,
                Fit::Free,
                "a remembered zoom is restored as a fixed zoom"
            );
            assert!(
                (app.zoom - reset_value).abs() < 1e-5,
                "restored reset percentage: {} vs {reset_value}",
                app.zoom
            );
            let t = pump_frames(&ctx, &mut app, screen, 1.0, 3);
            assert!(
                (app.zoom - reset_value).abs() < 1e-5,
                "frames keep the restored fixed zoom: {}",
                app.zoom
            );
            let tiny = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
            pump_frames(&ctx, &mut app, tiny, t, 2);
            assert_eq!(app.fit, Fit::Free);
            assert!(
                (app.zoom - reset_value).abs() < 1e-5,
                "resizing keeps the restored fixed zoom: {}",
                app.zoom
            );
            app.pdf_zoom_dirty
        };
        assert!(
            !pending,
            "merely opening, framing and resizing never schedules a write"
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn pdf_scroll_grid_and_flow_paths_never_store_fit_derived_zoom() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let data = temp_data_dir("pdf-zoom-modes");
        let store_path = data.join(crate::view_state::FILE_NAME);
        let screen = pdf_screen();
        let key = annotations_key(&sample_path());

        {
            let mut app = Ketab::with_settings_and_dir(
                Some(sample_path()),
                AppSettings::default(),
                data.clone(),
            );
            app.fit_window = false;
            let mut t = pump_frames(&ctx, &mut app, screen, 1.0, 3);
            assert!(
                app.doc
                    .as_ref()
                    .is_some_and(|d| d.kind == crate::book::Kind::Pdf),
                "sample.pdf must open as a PDF"
            );
            assert!((app.zoom - 1.0).abs() < 1e-6 && app.fit == Fit::Free);

            // Continuous scroll: fit-width is derived from the window, never stored.
            app.set_view_mode(true, &ctx);
            assert!(app.is_scroll());
            t = pump_frames(&ctx, &mut app, screen, t, 3);
            assert_eq!(app.fit, Fit::Width);
            assert!(
                (app.zoom - 1.0).abs() > 0.1,
                "scroll fit-width actually changed the zoom: {}",
                app.zoom
            );
            assert_eq!(
                app.view_state.zoom(&key),
                None,
                "scroll fit-width is not a remembered single-page zoom"
            );
            assert!(!app.pdf_zoom_dirty);
            assert!(!store_path.exists());
            // Even explicit zooming while in scroll does not touch the PDF zoom memory.
            app.apply_zoom_field(1.3, app.view_rect, &ctx);
            assert!(
                (app.zoom - 1.3).abs() < 1e-5,
                "scroll zoom works as before: {}",
                app.zoom
            );
            assert_eq!(
                app.view_state.zoom(&key),
                None,
                "scroll-mode zooming must not be saved as single-page zoom"
            );
            assert!(!app.pdf_zoom_dirty);
            assert!(!store_path.exists());

            // Returning to Single keeps the existing fit-page behaviour and does not save it.
            app.set_view_mode(false, &ctx);
            assert!(!app.is_scroll() && !app.is_multi() && !app.is_flow());
            t = pump_frames(&ctx, &mut app, screen, t, 3);
            assert_eq!(
                app.fit,
                Fit::Page,
                "returning to Single still fits the page"
            );
            let fit_page = app.zoom;
            assert!(
                fit_page < 0.95,
                "fit-page returned a fitted zoom: {fit_page}"
            );
            assert_eq!(
                app.view_state.zoom(&key),
                None,
                "automatic fit on returning to Single is never stored"
            );
            assert!(!app.pdf_zoom_dirty);
            assert!(!store_path.exists());

            // A genuine single-page zoom is stored, and leaving Single flushes it.
            app.apply_zoom_field(1.5, app.view_rect, &ctx);
            assert!((app.zoom - 1.5).abs() < 1e-6);
            assert_eq!(app.view_state.zoom(&key), Some(1.5));
            assert!(app.pdf_zoom_dirty);
            app.set_pages_per_view(2, &ctx);
            assert!(app.is_multi(), "two-page grid is active");
            assert!(
                !app.pdf_zoom_dirty,
                "leaving single-page viewing flushed the pending zoom"
            );
            assert_eq!(
                ViewState::load_from(&store_path).zoom(&key),
                Some(1.5),
                "the flushed value reached disk"
            );

            // Multi-page grid: fit-derived panes and pane zooming never overwrite or store.
            t = pump_frames(&ctx, &mut app, screen, t, 3);
            let grid = app
                .grid_layout(app.view_rect)
                .expect("two-page grid layout exists");
            assert_eq!(grid.cells.len(), 2);
            app.last_grid = Some(grid);
            app.zoom_pane_by(0, 2.0, None, &ctx);
            app.apply_zoom_field(2.5, app.view_rect, &ctx);
            assert!(
                (app.pane_effective_zoom(0) - 2.5).abs() < 1e-4,
                "grid pane zoom works: {}",
                app.pane_effective_zoom(0)
            );
            assert_eq!(
                app.view_state.zoom(&key),
                Some(1.5),
                "grid zooming must not overwrite the single-page memory"
            );
            assert!(!app.pdf_zoom_dirty, "grid zooming must not arm a write");
            assert_eq!(ViewState::load_from(&store_path).zoom(&key), Some(1.5));

            // Back to Single from the grid: existing fit-page behaviour, memory untouched.
            app.set_pages_per_view(1, &ctx);
            assert!(!app.is_multi());
            t = pump_frames(&ctx, &mut app, screen, t, 3);
            assert_eq!(
                app.fit,
                Fit::Page,
                "returning from the grid still fits the page"
            );
            assert!(
                (app.zoom - fit_page).abs() < 1e-3,
                "the fitted page zoom is restored from the unchanged window: {} vs {fit_page}",
                app.zoom
            );
            assert_eq!(
                app.view_state.zoom(&key),
                Some(1.5),
                "auto-fit after leaving the grid does not overwrite the memory"
            );
            assert!(
                !app.pdf_zoom_dirty,
                "auto-fit after leaving the grid never arms a write"
            );
            assert_eq!(ViewState::load_from(&store_path).zoom(&key), Some(1.5));
            let _ = t;
        }

        // Restart: the stored single-page zoom from before the grid visit wins.
        {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(1.0);
            let mut app = Ketab::with_settings_and_dir(
                Some(sample_path()),
                AppSettings::default(),
                data.clone(),
            );
            app.fit_window = false;
            assert_eq!(app.fit, Fit::Free);
            assert!(
                (app.zoom - 1.5).abs() < 1e-6,
                "restart restores 150% from before the grid visit: {}",
                app.zoom
            );
            pump_frames(&ctx, &mut app, screen, 1.0, 2);
            assert!((app.zoom - 1.5).abs() < 1e-6);
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn pdf_opened_directly_in_scroll_or_grid_keeps_existing_fit_and_stores_nothing() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let screen = pdf_screen();

        // Opened while continuous scroll is the active reading mode.
        let scroll_dir = temp_data_dir("pdf-zoom-open-scroll");
        {
            let mut app =
                Ketab::with_settings_and_dir(None, AppSettings::default(), scroll_dir.clone());
            app.fit_window = false;
            app.scroll = true;
            app.open_path(&sample_path());
            assert!(app.is_scroll(), "PDF opens in the active scroll mode");
            assert_eq!(app.fit, Fit::Width, "scroll opening keeps fit-width");
            assert!(
                (app.zoom - 1.0).abs() < 1e-6,
                "zoom starts at 1.0 until the first fit"
            );
            pump_frames(&ctx, &mut app, screen, 1.0, 3);
            assert_eq!(app.fit, Fit::Width);
            assert!(
                (app.zoom - 1.0).abs() > 0.1,
                "fit-width computed a window-derived zoom: {}",
                app.zoom
            );
            let key = app.doc_key.clone();
            assert_eq!(app.view_state.zoom(&key), None);
            assert!(!app.pdf_zoom_dirty);
            assert!(
                !scroll_dir.join(crate::view_state::FILE_NAME).exists(),
                "opening in scroll must not write a fit-derived zoom"
            );
        }
        let _ = std::fs::remove_dir_all(&scroll_dir);

        // Opened while the multi-page grid is the active reading mode.
        let grid_dir = temp_data_dir("pdf-zoom-open-grid");
        {
            let mut app =
                Ketab::with_settings_and_dir(None, AppSettings::default(), grid_dir.clone());
            app.fit_window = false;
            app.settings.pages_per_view = 2;
            app.open_path(&sample_path());
            assert!(app.is_multi(), "PDF opens in the active two-page grid");
            assert_eq!(
                app.fit,
                Fit::Page,
                "grid opening keeps the existing default fit field"
            );
            pump_frames(&ctx, &mut app, screen, 1.0, 3);
            let key = app.doc_key.clone();
            assert_eq!(app.view_state.zoom(&key), None);
            assert!(!app.pdf_zoom_dirty);
            assert!(
                !grid_dir.join(crate::view_state::FILE_NAME).exists(),
                "opening in the grid must not write a fit-derived zoom"
            );
        }
        let _ = std::fs::remove_dir_all(&grid_dir);
    }

    #[test]
    fn pdf_saved_zoom_is_not_restored_or_overwritten_by_scroll_opening() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let data = temp_data_dir("pdf-zoom-scroll-keeps-memory");
        let screen = pdf_screen();
        let key = annotations_key(&sample_path());

        // First visit in single mode stores 175%.
        {
            let mut app = Ketab::with_settings_and_dir(
                Some(sample_path()),
                AppSettings::default(),
                data.clone(),
            );
            app.fit_window = false;
            app.apply_zoom_field(1.75, app.view_rect, &ctx);
            assert_eq!(app.view_state.zoom(&key), Some(1.75));
            app.maybe_flush_debounced(Instant::now() + Duration::from_millis(450));
        }
        // Next launch happens to be in scroll mode: existing fit-width applies,
        // scroll zooming is ignored by the memory, and the stored 175% survives.
        {
            let mut app = Ketab::with_settings_and_dir(None, AppSettings::default(), data.clone());
            app.fit_window = false;
            app.scroll = true;
            app.open_path(&sample_path());
            pump_frames(&ctx, &mut app, screen, 1.0, 3);
            assert_eq!(app.fit, Fit::Width);
            assert!(
                app.zoom > 1.5,
                "scroll mode fitted the PDF to the window width: {}",
                app.zoom
            );
            assert_eq!(
                app.view_state.zoom(&key),
                Some(1.75),
                "fit-width in scroll did not overwrite the stored value"
            );
            app.apply_zoom_field(1.2, app.view_rect, &ctx);
            assert!(!app.pdf_zoom_dirty);
            app.set_view_mode(false, &ctx);
            pump_frames(&ctx, &mut app, screen, 2.0, 3);
            assert_eq!(
                app.fit,
                Fit::Page,
                "returning to Single keeps the existing fit-page behaviour"
            );
            assert_eq!(
                app.view_state.zoom(&key),
                Some(1.75),
                "automatic fit after scroll did not overwrite the stored value"
            );
            assert!(!app.pdf_zoom_dirty);
        }
        let disk = ViewState::load_from(&data.join(crate::view_state::FILE_NAME));
        assert_eq!(
            disk.zoom(&key),
            Some(1.75),
            "the stored single-page zoom survived the scroll-mode session"
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn epub_initial_open_still_auto_fits_page_and_never_writes_zoom_memory() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let data = temp_data_dir("epub-zoom-unchanged");
        let store_path = data.join(crate::view_state::FILE_NAME);
        let screen = pdf_screen();
        let mut app =
            Ketab::with_settings_and_dir(Some(book_path()), AppSettings::default(), data.clone());
        app.fit_window = false;
        assert!(
            app.doc
                .as_ref()
                .is_some_and(|d| d.kind == crate::book::Kind::Epub),
            "sample.epub must open as an EPUB"
        );
        assert_eq!(app.fit, Fit::Page, "EPUB initial state is still fit-page");
        let t = pump_frames(&ctx, &mut app, screen, 1.0, 4);
        let (pw, ph) = app.page_size_of(app.page);
        let expected_fit = ((app.view_rect.width() - 12.0) / pw)
            .min((app.view_rect.height() - 12.0) / ph)
            .clamp(MIN_ZOOM, MAX_ZOOM);
        assert_eq!(app.fit, Fit::Page, "EPUB first open still auto-fits");
        assert!(
            (app.zoom - expected_fit).abs() < 1e-5,
            "EPUB opens fitted to the window: {} vs {expected_fit}",
            app.zoom
        );
        let epub_key = app.doc_key.clone();
        // Explicit zooming an EPUB works as before but is not persisted by the PDF zoom store.
        app.apply_zoom_field(1.5, app.view_rect, &ctx);
        assert!((app.zoom - 1.5).abs() < 1e-5);
        assert_eq!(app.fit, Fit::Free);
        assert_eq!(
            app.view_state.zoom(&epub_key),
            None,
            "EPUB zoom is never stored here"
        );
        assert!(!app.pdf_zoom_dirty);
        // Resizing under the EPUB's fixed zoom also writes nothing.
        pump_frames(
            &ctx,
            &mut app,
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 700.0)),
            t,
            2,
        );
        assert_eq!(app.view_state.zoom(&epub_key), None);
        assert!(!app.pdf_zoom_dirty);
        assert!(
            !store_path.exists(),
            "no PDF zoom store is created for EPUB reading"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn pdf_profile_reload_keeps_remembered_or_default_fixed_zoom_instead_of_refitting() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let screen = pdf_screen();
        let key = annotations_key(&sample_path());

        // A never-zoomed PDF reloaded for a performance-profile change stays at 100%.
        let fresh_dir = temp_data_dir("pdf-zoom-profile-fresh");
        {
            let mut app = Ketab::with_settings_and_dir(
                Some(sample_path()),
                AppSettings::default(),
                fresh_dir.clone(),
            );
            app.fit_window = false;
            let t = pump_frames(&ctx, &mut app, screen, 1.0, 3);
            assert!((app.zoom - 1.0).abs() < 1e-6 && app.fit == Fit::Free);
            app.reopen_for_profile_change();
            assert_eq!(
                app.fit,
                Fit::Free,
                "reloading a never-zoomed PDF stays fixed at 100%, not fit-page"
            );
            assert!(
                (app.zoom - 1.0).abs() < 1e-6,
                "profile reload keeps 100%, got {}",
                app.zoom
            );
            pump_frames(&ctx, &mut app, screen, t, 3);
            assert!(
                (app.zoom - 1.0).abs() < 1e-6,
                "first frames after profile reload stay at 100%: {}",
                app.zoom
            );
            assert_eq!(app.fit, Fit::Free);
            assert_eq!(app.doc_key, key);
            assert_eq!(
                app.view_state.zoom(&key),
                None,
                "profile reload is not an explicit zoom action"
            );
            assert!(!app.pdf_zoom_dirty);
            assert!(!fresh_dir.join(crate::view_state::FILE_NAME).exists());
        }
        let _ = std::fs::remove_dir_all(&fresh_dir);

        // A zoomed PDF keeps its remembered 175% across the reload, even while
        // that change is still only in memory waiting for the debounce.
        let zoomed_dir = temp_data_dir("pdf-zoom-profile-zoomed");
        {
            let mut app = Ketab::with_settings_and_dir(
                Some(sample_path()),
                AppSettings::default(),
                zoomed_dir.clone(),
            );
            app.fit_window = false;
            let mut t = pump_frames(&ctx, &mut app, screen, 1.0, 3);
            assert_eq!(app.doc_key, key);
            app.apply_zoom_field(1.75, app.view_rect, &ctx);
            assert!((app.zoom - 1.75).abs() < 1e-6);
            assert_eq!(app.view_state.zoom(&key), Some(1.75));
            assert!(app.pdf_zoom_dirty);
            app.reopen_for_profile_change();
            assert_eq!(app.fit, Fit::Free);
            assert!(
                (app.zoom - 1.75).abs() < 1e-6,
                "profile reload keeps the remembered 175%, got {}",
                app.zoom
            );
            t = pump_frames(&ctx, &mut app, screen, t, 3);
            assert!(
                (app.zoom - 1.75).abs() < 1e-6,
                "first frames after profile reload keep 175%: {}",
                app.zoom
            );
            let smaller = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(820.0, 560.0));
            pump_frames(&ctx, &mut app, smaller, t, 2);
            assert!(
                (app.zoom - 1.75).abs() < 1e-6,
                "resizing after profile reload keeps 175%: {}",
                app.zoom
            );
            assert_eq!(
                app.view_state.zoom(&key),
                Some(1.75),
                "reload did not overwrite the stored zoom"
            );
        } // Drop flushes the pending 1.75.
        assert_eq!(
            ViewState::load_from(&zoomed_dir.join(crate::view_state::FILE_NAME)).zoom(&key),
            Some(1.75)
        );
        let _ = std::fs::remove_dir_all(&zoomed_dir);
    }

    #[test]
    fn pdf_real_double_click_reset_fits_page_and_remembers_effective_percent() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(sample_path()), "pdf-zoom-dblclick");
        app.fit_window = false;
        let screen = pdf_screen();
        let mut t = pump_frames(&ctx, &mut app, screen, 1.0, 3);
        let key = app.doc_key.clone();
        app.apply_zoom_field(1.75, app.view_rect, &ctx);
        assert!((app.zoom - 1.75).abs() < 1e-6);
        assert_eq!(app.fit, Fit::Free);
        let pos = app.view_rect.center();
        let press = egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        };
        let release = egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        };
        // Two real clicks inside egui's double-click window on the reading surface.
        headless_frame_in(
            &ctx,
            &mut app,
            screen,
            vec![egui::Event::PointerMoved(pos)],
            t,
        );
        t += 0.05;
        headless_frame_in(&ctx, &mut app, screen, vec![press.clone()], t);
        t += 0.04;
        headless_frame_in(&ctx, &mut app, screen, vec![release.clone()], t);
        t += 0.06;
        headless_frame_in(&ctx, &mut app, screen, vec![press], t);
        t += 0.04;
        headless_frame_in(&ctx, &mut app, screen, vec![release], t);
        t += 0.08;
        headless_frame_in(&ctx, &mut app, screen, vec![], t);
        t += 0.05;
        assert_eq!(
            app.fit,
            Fit::Page,
            "double-click resets single-page PDF viewing to fit page"
        );
        let (pw, ph) = app.page_size_of(app.page);
        let expected = ((app.view_rect.width() - 12.0) / pw)
            .min((app.view_rect.height() - 12.0) / ph)
            .clamp(MIN_ZOOM, MAX_ZOOM);
        assert!(
            (app.zoom - expected).abs() < 1e-4,
            "double-click lands on the fitted percentage: {} vs {expected}",
            app.zoom
        );
        assert!(
            app.zoom < 0.95,
            "double-click fit is below 100% at this window size: {}",
            app.zoom
        );
        let remembered = app.zoom;
        assert_eq!(
            app.view_state.zoom(&key),
            Some(remembered),
            "double-click reset remembers its effective percentage"
        );
        assert!(app.pdf_zoom_dirty);
        // The auto-fit on the following frames must not overwrite the remembered value.
        pump_frames(&ctx, &mut app, screen, t, 3);
        assert_eq!(app.fit, Fit::Page);
        assert_eq!(
            app.view_state.zoom(&key),
            Some(remembered),
            "following auto-fit frames keep the reset percentage"
        );
        app.maybe_flush_debounced(Instant::now() + Duration::from_millis(450));
        assert_eq!(
            ViewState::load_from(&app.data_dir.join(crate::view_state::FILE_NAME)).zoom(&key),
            Some(remembered)
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    // -- EPUB selection, RTL copy, and semantic highlights across layouts ----

    #[test]
    fn rtl_epub_selection_copies_logically_and_highlights_follow_typography_modes_and_flow() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let data = temp_data_dir("rtl-epub-select-highlight");
        let mut app = Ketab::with_settings_and_dir(
            Some(rtl_book_path()),
            AppSettings::default(),
            data.clone(),
        );
        app.fit_window = false;
        let mut t = 1.0;
        for _ in 0..5 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        assert_eq!(app.page, 0);
        let doc = app.doc.clone().expect("RTL fixture opens");
        assert_eq!(doc.kind, crate::book::Kind::Epub);
        let boxes = doc.epub_text_boxes(0);
        assert!(
            boxes.len() >= 6,
            "page one has the Persian heading and paragraphs: {}",
            boxes.len()
        );
        assert_eq!((boxes[0].canon, boxes[1].canon), (0, 1));
        assert!(
            boxes[0].rect[0] > boxes[1].rect[0],
            "the Persian heading is laid out right to left"
        );
        let expected = doc.epub_copy_text(0, 5);
        assert_eq!(expected, "چراغدان کاغذی\nسلام دنیا؛ چطور هستید؟");
        let pane = single_pane(&app);
        let from = epub_canon_center(&app, &pane, 0);
        let to = epub_canon_center(&app, &pane, 5);
        let (next, outputs) =
            headless_drag_outputs(&ctx, &mut app, from, to, egui::Modifiers::default(), t);
        t = next;
        assert!(
            copied_texts(&outputs).is_empty(),
            "selecting never writes to the clipboard"
        );
        let sel = app
            .selection
            .clone()
            .expect("default drag on RTL EPUB text selects it");
        match &sel {
            Selection::Epub(e) => {
                assert_eq!((e.start_word, e.end_word), (0, 5));
                assert_eq!(
                    e.text, expected,
                    "Persian selection copies in logical order, not mirrored visual order"
                );
            }
            other => panic!("expected EPUB selection, got {other:?}"),
        }
        let colors = app.active_colors();
        let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
        t += 0.05;
        assert!(
            output_has_fill(&frame, highlighter::selection_color(&colors)),
            "the selected RTL line(s) paint a visual selection"
        );

        // Ctrl+C copies the exact logical text on explicit request.
        let ctrl = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        let key = |pressed| egui::Event::Key {
            key: egui::Key::C,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: ctrl,
        };
        let outputs = vec![
            headless_frame_mods(&ctx, &mut app, vec![key(true)], t, ctrl),
            headless_frame_mods(&ctx, &mut app, vec![key(false)], t + 0.03, ctrl),
        ];
        assert_eq!(copied_texts(&outputs), vec![expected.clone()]);
        t += 0.08;

        // Custom highlight: stored as a semantic canonical range, never screen x/y.
        let custom = [255, 142, 68];
        let id = app
            .apply_highlight_color(custom)
            .expect("EPUB selection becomes a highlight");
        let anchor = app.annotations.highlights(&app.doc_key)[0].anchor.clone();
        match &anchor {
            HighlightAnchor::Epub(r) => assert_eq!(
                (r.start_word, r.start_offset, r.end_word, r.end_offset),
                (0, 0, 6, 0)
            ),
            other => panic!("expected semantic EPUB anchor, got {other:?}"),
        }
        let wash = highlighter::wash_color(custom, &colors);
        let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
        assert!(
            output_has_fill(&frame, wash),
            "fixed page paints the EPUB highlight"
        );
        let mid_box = boxes
            .iter()
            .find(|b| b.canon == 3)
            .expect("word on the first Persian paragraph");
        let mid_r = mid_box.rect;
        let mid_pos = pane.screen.min
            + egui::vec2(
                (mid_r[0] + mid_r[2]) * 0.5 / 1000.0 * pane.screen.width(),
                (mid_r[1] + mid_r[3]) * 0.5 / 1400.0 * pane.screen.height(),
            );
        assert_eq!(
            app.user_highlight_at(&doc, &pane, mid_pos),
            Some(id),
            "right-click hit testing finds the highlighted RTL word"
        );
        assert_eq!(
            AnnotationStore::load_from(&data.join("annotations.json")).highlights(&app.doc_key),
            app.annotations.highlights(&app.doc_key)
        );

        // Change font size and spacing: semantic highlight survives reflow and paints again on its page.
        app.settings.font.size = 38.0;
        app.settings.font.line_spacing = 1.72;
        app.settings.font.letter_spacing = 0.35;
        app.apply_typography(&ctx);
        assert!(
            app.selection.is_none(),
            "selection is cleared on typography change"
        );
        let doc2 = app.doc.clone().unwrap();
        assert_eq!(
            doc2.epub_copy_text(0, 5),
            expected,
            "canonical copy is unchanged by typography"
        );
        app.go_to_document_page(0, &ctx);
        let mut saw_fixed = false;
        for _ in 0..4 {
            let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
            t += 0.05;
            if output_has_fill(&frame, wash) {
                saw_fixed = true;
                break;
            }
        }
        assert!(saw_fixed, "the highlight re-resolves and paints after font size, line spacing and letter spacing change");
        assert_eq!(
            app.annotations.highlights(&app.doc_key)[0].anchor,
            anchor,
            "reflow never rewrites the anchor"
        );

        // Continuous Scroll paints the same anchor.
        app.set_view_mode(true, &ctx);
        let mut saw_scroll = false;
        for _ in 0..4 {
            app.scroll_to_page(0);
            app.clamp_scroll(app.view_rect);
            let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
            t += 0.05;
            if output_has_fill(&frame, wash) {
                saw_scroll = true;
                break;
            }
        }
        assert!(saw_scroll, "Scroll mode paints the semantic EPUB highlight");

        // Multi-page grid paints it on whichever page now holds the passage.
        app.set_view_mode(false, &ctx);
        app.set_pages_per_view(2, &ctx);
        let mut saw_grid = false;
        for _ in 0..4 {
            app.go_to_document_page(0, &ctx);
            let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
            t += 0.05;
            if output_has_fill(&frame, wash) {
                saw_grid = true;
                break;
            }
        }
        assert!(
            saw_grid,
            "multi-page view paints the semantic EPUB highlight"
        );

        // Flow mode paints it too, and default drag now selects text instead of panning.
        app.enter_flow(&ctx);
        let mut saw_flow = false;
        for _ in 0..5 {
            let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
            t += 0.05;
            if output_has_fill(&frame, wash) {
                saw_flow = true;
            }
        }
        assert!(app.is_flow() && app.flow_state.is_some());
        assert!(app.doc.as_ref().unwrap().current_flow_layout().is_some());
        assert!(saw_flow, "Flow mode paints the semantic EPUB highlight");
        let view = app.view_rect;
        let pane = app
            .flow_visible_panes(view, 1.0)
            .into_iter()
            .find(|p| {
                let doc = app.doc.as_ref().unwrap();
                doc.epub_text_boxes(p.page)
                    .iter()
                    .filter(|b| {
                        let (cw, ch) = doc.page_size(p.page);
                        let c = p.screen.min
                            + egui::vec2(
                                (b.rect[0] + b.rect[2]) * 0.5 / cw * p.screen.width(),
                                (b.rect[1] + b.rect[3]) * 0.5 / ch * p.screen.height(),
                            );
                        view.shrink(4.0).contains(c)
                    })
                    .count()
                    >= 4
            })
            .expect("a Flow column has at least four visible words");
        let flow_boxes = app.doc.as_ref().unwrap().epub_text_boxes(pane.page);
        let (cw, ch) = app.doc.as_ref().unwrap().page_size(pane.page);
        let visible: Vec<u32> = flow_boxes
            .iter()
            .filter(|b| {
                let c = pane.screen.min
                    + egui::vec2(
                        (b.rect[0] + b.rect[2]) * 0.5 / cw * pane.screen.width(),
                        (b.rect[1] + b.rect[3]) * 0.5 / ch * pane.screen.height(),
                    );
                view.shrink(4.0).contains(c)
            })
            .map(|b| b.canon)
            .collect();
        let (a, b) = (visible[0], visible[3]);
        let flow_from = epub_canon_center(&app, &pane, a);
        let flow_to = epub_canon_center(&app, &pane, b);
        let flow_expected = app.doc.as_ref().unwrap().epub_copy_text(a.min(b), a.max(b));
        let camera_before = {
            let st = app.flow_state.as_ref().unwrap();
            (st.camera_x, st.camera_y, st.row, app.zoom)
        };
        let (next, outputs) = headless_drag_outputs(
            &ctx,
            &mut app,
            flow_from,
            flow_to,
            egui::Modifiers::default(),
            t,
        );
        t = next;
        assert!(copied_texts(&outputs).is_empty());
        match app
            .selection
            .clone()
            .expect("default Flow drag selects text")
        {
            Selection::Epub(e) => {
                assert_eq!((e.start_word, e.end_word), (a.min(b), a.max(b)));
                assert_eq!(
                    e.text, flow_expected,
                    "Flow selection copies in logical order"
                );
            }
            other => panic!("expected EPUB selection in Flow, got {other:?}"),
        }
        let camera_after = {
            let st = app.flow_state.as_ref().unwrap();
            (st.camera_x, st.camera_y, st.row, app.zoom)
        };
        assert_eq!(
            camera_after, camera_before,
            "selecting in Flow never moves the camera or changes zoom"
        );

        // Pan mode and Ctrl+drag move the same Flow camera and select nothing.
        app.clear_selection();
        let drag_from = egui::pos2(view.center().x, view.center().y);
        let drag_to = drag_from - egui::vec2(0.0, 64.0);
        app.pan_mode = true;
        let cam_before = app.flow_state.as_ref().unwrap().camera_y;
        let (next, _) = headless_drag_outputs(
            &ctx,
            &mut app,
            drag_from,
            drag_to,
            egui::Modifiers::default(),
            t,
        );
        t = next;
        assert!(app.selection.is_none(), "Flow Pan mode does not select");
        assert!(
            app.flow_state.as_ref().unwrap().camera_y > cam_before + 1.0,
            "Flow Pan mode drags the column: {cam_before} -> {:?}",
            app.flow_state.as_ref().unwrap().camera_y
        );
        app.pan_mode = false;
        let cam_before = app.flow_state.as_ref().unwrap().camera_y;
        let (next, _) = headless_drag_outputs(&ctx, &mut app, drag_from, drag_to, ctrl, t);
        t = next;
        assert!(
            app.selection.is_none(),
            "Ctrl+drag pans in Flow without selecting"
        );
        assert!(
            app.flow_state.as_ref().unwrap().camera_y > cam_before + 1.0,
            "Ctrl+drag moves the Flow camera"
        );
        assert!(!app.pan_mode, "Ctrl panning is temporary");

        // Fresh app from the same data dir restores the custom-colour semantic highlight from disk.
        drop(app);
        let mut reopened = Ketab::with_settings_and_dir(
            Some(rtl_book_path()),
            AppSettings::default(),
            data.clone(),
        );
        reopened.fit_window = false;
        let mut shown = false;
        for _ in 0..6 {
            let frame = headless_frame_mods(&ctx, &mut reopened, vec![], t, Default::default());
            t += 0.05;
            if output_has_fill(&frame, wash) {
                shown = true;
                break;
            }
        }
        assert!(
            shown,
            "EPUB highlight returns in a fresh app session with no library enabled"
        );
        assert_eq!(
            reopened.annotations.highlights(&reopened.doc_key)[0].color,
            custom
        );
        assert_eq!(
            reopened.annotations.highlights(&reopened.doc_key)[0].anchor,
            anchor
        );
        drop(reopened);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn epub_drag_selection_works_in_scroll_and_multi_page_panes() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(rtl_book_path()), "rtl-epub-scroll-grid-select");
        let mut t = 1.0;
        for _ in 0..5 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        let doc = app.doc.clone().unwrap();

        // Continuous Scroll: drag across Persian words on page zero.
        app.set_view_mode(true, &ctx);
        app.scroll_to_page(0);
        app.clamp_scroll(app.view_rect);
        for _ in 0..3 {
            app.scroll_to_page(0);
            app.clamp_scroll(app.view_rect);
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        let pane = app
            .visible_pages(app.view_rect, 1.0)
            .into_iter()
            .find(|(page, _)| *page == 0)
            .map(|(page, screen)| PagePane {
                page,
                screen,
                clip: app.view_rect,
                zoom: app.zoom,
                selected: false,
            })
            .expect("page zero visible in Scroll");
        let boxes = doc.epub_text_boxes(0);
        let visible: Vec<u32> = boxes
            .iter()
            .filter(|b| {
                let (cw, ch) = doc.page_size(0);
                let c = pane.screen.min
                    + egui::vec2(
                        (b.rect[0] + b.rect[2]) * 0.5 / cw * pane.screen.width(),
                        (b.rect[1] + b.rect[3]) * 0.5 / ch * pane.screen.height(),
                    );
                app.view_rect.shrink(4.0).contains(c)
            })
            .map(|b| b.canon)
            .collect();
        assert!(
            visible.len() >= 6,
            "enough of page zero visible in Scroll: {}",
            visible.len()
        );
        let (a, b) = (visible[2], visible[5]);
        let expected = doc.epub_copy_text(a.min(b), a.max(b));
        let from = epub_canon_center(&app, &pane, a);
        let to = epub_canon_center(&app, &pane, b);
        let (next, _) =
            headless_drag_outputs(&ctx, &mut app, from, to, egui::Modifiers::default(), t);
        t = next;
        match app
            .selection
            .clone()
            .expect("drag selects EPUB text in Scroll")
        {
            Selection::Epub(e) => {
                assert_eq!((e.start_word, e.end_word), (a.min(b), a.max(b)));
                assert_eq!(e.text, expected);
            }
            other => panic!("expected EPUB selection, got {other:?}"),
        }

        // Multi-page view: select inside the first painted grid cell.
        app.set_view_mode(false, &ctx);
        app.set_pages_per_view(2, &ctx);
        for _ in 0..4 {
            headless_frame(&ctx, &mut app, vec![], t);
            t += 0.05;
        }
        assert!(app.is_multi() && app.last_grid.as_ref().is_some_and(|g| g.cells.len() >= 2));
        let pane = grid_pane(&app, 0);
        let boxes = doc.epub_text_boxes(pane.page);
        let visible: Vec<u32> = boxes
            .iter()
            .filter(|b| {
                let (cw, ch) = doc.page_size(pane.page);
                let c = pane.screen.min
                    + egui::vec2(
                        (b.rect[0] + b.rect[2]) * 0.5 / cw * pane.screen.width(),
                        (b.rect[1] + b.rect[3]) * 0.5 / ch * pane.screen.height(),
                    );
                pane.clip.shrink(3.0).contains(c)
            })
            .map(|b| b.canon)
            .collect();
        assert!(
            visible.len() >= 5,
            "enough of the first grid page visible: {}",
            visible.len()
        );
        let (a, b) = (visible[1], visible[4]);
        let expected = doc.epub_copy_text(a.min(b), a.max(b));
        let from = epub_canon_center(&app, &pane, a);
        let to = epub_canon_center(&app, &pane, b);
        let (next, _) =
            headless_drag_outputs(&ctx, &mut app, from, to, egui::Modifiers::default(), t);
        let _ = next;
        match app
            .selection
            .clone()
            .expect("drag selects EPUB text in a multi-page pane")
        {
            Selection::Epub(e) => {
                assert_eq!((e.start_word, e.end_word), (a.min(b), a.max(b)));
                assert_eq!(e.text, expected);
            }
            other => panic!("expected EPUB selection, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn pdf_first_open_stays_top_aligned_when_initial_window_resize_lands_next_frame() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let data = temp_data_dir("pdf-top-shrink");
        let mut app =
            Ketab::with_settings_and_dir(Some(sample_path()), AppSettings::default(), data.clone());
        app.fit_window = false;
        let wide = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1440.0, 900.0));
        let shrunk = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1366.0, 700.0));
        let _ = headless_frame_in(&ctx, &mut app, wide, vec![], 1.0);
        let first_view = app.view_rect;
        let first_page = app.page_screen_rect(first_view, 1.0);
        assert!(
            (first_page.min.y - (first_view.min.y + 10.0)).abs() < 0.05,
            "first pass top aligned: {first_page:?} in {first_view:?}"
        );
        assert!(app.pdf_open_at_top, "still armed for a pending resize");
        // The automatic window shrink requested on frame one lands on frame two.
        let _ = headless_frame_in(&ctx, &mut app, shrunk, vec![], 1.05);
        let second_view = app.view_rect;
        assert!(
            second_view.height() < first_view.height() - 50.0,
            "window really shrank: {first_view:?} -> {second_view:?}"
        );
        let second_page = app.page_screen_rect(second_view, 1.0);
        assert!(
            (second_page.min.y - (second_view.min.y + 10.0)).abs() < 0.05,
            "shrink re-aligns page top to new viewport: {second_page:?} in {second_view:?}"
        );
        assert!(
            (app.zoom - 1.0).abs() < 1e-6 && app.fit == Fit::Free,
            "alignment never changes fixed 100%"
        );
        let _ = headless_frame_in(&ctx, &mut app, shrunk, vec![], 1.1);
        assert!(
            !app.pdf_open_at_top,
            "alignment disarms after a stable pass"
        );
        // A later user resize must keep the page where it is.
        let before = app.center;
        let _ = headless_frame_in(
            &ctx,
            &mut app,
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1500.0, 880.0)),
            vec![],
            1.15,
        );
        assert_eq!(
            app.center, before,
            "later resizes never move a fixed-zoom page"
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn selection_clears_when_search_scrubber_or_mode_changes_move_away() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(sample_path()), "selection-stale-nav");
        app.fit_window = false;
        let mut t = 1.0;
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1440.0, 803.0));
        for _ in 0..4 {
            let _ = headless_frame_in(&ctx, &mut app, view, vec![], t);
            t += 0.05;
        }
        let select_first_words = |ctx: &egui::Context, app: &mut Ketab, t: f64| -> f64 {
            let from = pdf_word_screen_center(app, 0);
            let to = pdf_word_screen_center(app, 2);
            let (next, _) =
                headless_drag_outputs(ctx, app, from, to, egui::Modifiers::default(), t);
            assert_eq!(
                app.selection.as_ref().map(|s| s.text()),
                Some("Ketab test fixture")
            );
            next
        };
        assert!(app.selection.is_none());
        t = select_first_words(&ctx, &mut app, t);
        // Search jump to the other page must not leave a hidden p.1 selection active.
        app.show_search = true;
        app.search_query = "Ketab".into();
        assert!(app.run_search(&ctx));
        assert!(app.search_hits.len() >= 2);
        app.search_index = 1;
        app.jump_to_current_hit(&ctx);
        assert!(
            app.selection.is_none(),
            "search jump clears the old selection"
        );
        assert_eq!(app.page, 1);
        let frame = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
        let ctrl = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        let copy = egui::Event::Key {
            key: egui::Key::C,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: ctrl,
        };
        let output = headless_frame_mods(&ctx, &mut app, vec![copy], t + 0.05, ctrl);
        assert!(!output_has_fill(
            &frame,
            highlighter::selection_color(&app.active_colors())
        ));
        assert!(
            copied_texts(&[output]).is_empty(),
            "Ctrl+C after the jump cannot copy the old page's hidden phrase"
        );
        t += 0.1;

        // Scrubber jump away from a selected page also clears it.
        app.close_search(&ctx);
        app.go_to_document_page(0, &ctx);
        let _ = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
        t += 0.05;
        t = select_first_words(&ctx, &mut app, t);
        app.apply_scrubber_progress(1.0, app.view_rect, &ctx);
        assert!(
            app.selection.is_none(),
            "scrubber page jump clears selection"
        );
        assert_eq!(app.page, 1);

        // Scroll selection then switching to Single must not remain active on another page.
        app.go_to_document_page(0, &ctx);
        app.set_view_mode(true, &ctx);
        app.scroll_to_page(0);
        app.clamp_scroll(app.view_rect);
        for _ in 0..3 {
            let _ = headless_frame_mods(&ctx, &mut app, vec![], t, Default::default());
            t += 0.05;
        }
        let from = pdf_word_screen_center(&app, 0);
        let to = pdf_word_screen_center(&app, 2);
        let (next, _) =
            headless_drag_outputs(&ctx, &mut app, from, to, egui::Modifiers::default(), t);
        t = next;
        assert!(app.selection.is_some());
        app.set_view_mode(false, &ctx);
        assert!(
            app.selection.is_none(),
            "Scroll -> Single clears the old selection"
        );
        let _ = t;
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn pdf_contents_and_search_jumps_keep_the_readers_fixed_zoom() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(sample_path()), "pdf-nav-keeps-zoom");
        app.fit_window = false;
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1440.0, 803.0));
        let mut t = 1.0;
        for _ in 0..4 {
            let _ = headless_frame_in(&ctx, &mut app, view, vec![], t);
            t += 0.05;
        }
        app.apply_zoom_field(1.75, app.view_rect, &ctx);
        let zoom = app.zoom;
        assert_eq!(app.fit, Fit::Free);
        // Contents / Notes / Bookmarks jump to page two.
        app.go_to_document_page(1, &ctx);
        assert_eq!(app.page, 1);
        assert!(
            (app.zoom - zoom).abs() < 1e-6,
            "Contents jump keeps 175%, not fit-page: {}",
            app.zoom
        );
        assert_eq!(app.fit, Fit::Free);
        let top_checked = app.page_screen_rect(app.view_rect, 1.0);
        assert!(
            top_checked.min.x <= app.view_rect.max.x && top_checked.max.x >= app.view_rect.min.x,
            "page visible after jump"
        );

        // Find-in-document jumps back to page one, keeps the same zoom and makes the match visible.
        app.show_search = true;
        app.search_query = "one".into();
        assert!(app.run_search(&ctx));
        let hit = app.search_hits[0].clone();
        assert_eq!(hit.page, 0);
        app.search_index = 0;
        app.jump_to_current_hit(&ctx);
        assert_eq!(app.page, 0);
        assert!(
            (app.zoom - zoom).abs() < 1e-6,
            "search jump keeps the fixed zoom: {}",
            app.zoom
        );
        assert_eq!(app.fit, Fit::Free);
        let _ = headless_frame_in(&ctx, &mut app, view, vec![], t);
        let page_rect = app.page_screen_rect(app.view_rect, 1.0);
        let (pw, ph) = app.page_size();
        let z = app.zoom;
        let r = hit.rects[0];
        let hit_center = egui::pos2(
            page_rect.min.x + (r[0] + r[2]) * 0.5 / pw * page_rect.width(),
            page_rect.min.y + (r[1] + r[3]) * 0.5 / ph * page_rect.height(),
        );
        assert!(
            app.view_rect.contains(hit_center),
            "match lies inside the viewport after search jump: hit_center {hit_center:?}, view {:?}, page_rect {page_rect:?}, center {:?}, hit rect {r:?}, page {pw}x{ph}, z {z}",
            app.view_rect, app.center
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn highlighter_palette_sits_below_the_real_toolbar_and_below_the_restore_pill() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut app = app_with(Some(rtl_book_path()), "palette-anchor");
        app.fit_window = false;
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1150.0, 880.0));
        let mut t = 1.0;
        for _ in 0..4 {
            let _ = headless_frame_in(&ctx, &mut app, screen, vec![], t);
            t += 0.05;
        }
        app.show_highlighter = true;
        let _ = headless_frame_in(&ctx, &mut app, screen, vec![], t);
        t += 0.05;
        let _ = headless_frame_in(&ctx, &mut app, screen, vec![], t);
        let palette = ctx
            .memory(|m| m.area_rect(egui::Id::new("ketab-highlighter-palette")))
            .expect("palette laid out");
        assert!(
            app.top_ui_bottom > 100.0,
            "real toolbar bottom measured: {}",
            app.top_ui_bottom
        );
        assert!(palette.top() >= app.top_ui_bottom + 4.0, "palette sits below wrapped toolbar instead of covering it: palette {palette:?}, toolbar bottom {}", app.top_ui_bottom);
        assert!(
            palette.bottom() <= screen.bottom() && palette.right() <= screen.right(),
            "palette fits the window: {palette:?}"
        );

        // With the toolbar collapsed, H can still open the palette; it must sit below the only restore button.
        app.top_collapsed = true;
        let _ = headless_frame_in(&ctx, &mut app, screen, vec![], t);
        t += 0.05;
        let _ = headless_frame_in(&ctx, &mut app, screen, vec![], t);
        let palette_collapsed = ctx
            .memory(|m| m.area_rect(egui::Id::new("ketab-highlighter-palette")))
            .expect("collapsed palette laid out");
        let restore = ctx
            .memory(|m| m.area_rect(egui::Id::new("ketab-restore-toolbar")))
            .expect("restore pill laid out");
        assert!(
            palette_collapsed.top() >= restore.bottom() + 4.0,
            "palette clears restore control: palette {palette_collapsed:?}, restore {restore:?}"
        );
        assert!(
            palette_collapsed.bottom() <= screen.bottom(),
            "collapsed palette fits window: {palette_collapsed:?}"
        );
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }

    #[test]
    fn epub_drag_selection_crosses_flow_columns_and_multi_page_cells() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1440.0, 803.0));
        let mut t = 1.0;

        // Two Flow columns in one fitted spread: press in the left column and
        // release over a word in the right column.
        let mut app = app_with(Some(rtl_book_path()), "rtl-epub-cross-flow");
        app.fit_window = false;
        app.settings.flow_columns = 2;
        for _ in 0..5 {
            let _ = headless_frame_in(&ctx, &mut app, view, vec![], t);
            t += 0.05;
        }
        app.enter_flow(&ctx);
        for _ in 0..5 {
            let _ = headless_frame_in(&ctx, &mut app, view, vec![], t);
            t += 0.05;
        }
        assert!(
            app.is_flow()
                && app
                    .flow_state
                    .as_ref()
                    .is_some_and(|st| st.layout.columns == 2)
        );
        let doc = app.doc.clone().unwrap();
        let panes = app.flow_visible_panes(app.view_rect, 1.0);
        assert!(
            panes.len() >= 2,
            "both Flow columns visible: {}",
            panes.len()
        );
        let visible_in = |pane: &PagePane| -> Vec<u32> {
            let boxes = doc.epub_text_boxes(pane.page);
            let (cw, ch) = doc.page_size(pane.page);
            boxes
                .iter()
                .filter(|b| {
                    let c = pane.screen.min
                        + egui::vec2(
                            (b.rect[0] + b.rect[2]) * 0.5 / cw * pane.screen.width(),
                            (b.rect[1] + b.rect[3]) * 0.5 / ch * pane.screen.height(),
                        );
                    app.view_rect.shrink(4.0).contains(c)
                })
                .map(|b| b.canon)
                .collect()
        };
        let first = visible_in(&panes[0]);
        let second = visible_in(&panes[1]);
        assert!(
            first.len() >= 3 && second.len() >= 3,
            "words visible in both columns: {} / {}",
            first.len(),
            second.len()
        );
        let a = first[1];
        let b = second[1];
        assert_ne!(panes[0].page, panes[1].page);
        assert!(
            b > a,
            "second column holds later logical words: {a} then {b}"
        );
        let expected = doc.epub_copy_text(a, b);
        let from = epub_canon_center(&app, &panes[0], a);
        let to = epub_canon_center(&app, &panes[1], b);
        assert!(app.view_rect.contains(from) && app.view_rect.contains(to));
        let (next, _) =
            headless_drag_outputs(&ctx, &mut app, from, to, egui::Modifiers::default(), t);
        match app
            .selection
            .clone()
            .expect("cross-column Flow drag selects one semantic range")
        {
            Selection::Epub(e) => {
                assert_eq!(
                    (e.start_word, e.end_word),
                    (a, b),
                    "drag from Flow column 1 into column 2 spans both columns"
                );
                assert_eq!(e.text, expected);
                assert!(
                    e.text.chars().count() > 40 && e.text.contains('\n'),
                    "passage covers the end of column one and start of column two"
                );
            }
            other => panic!("expected EPUB selection, got {other:?}"),
        }
        let frame = headless_frame_mods(&ctx, &mut app, vec![], next, Default::default());
        let selected_color = highlighter::selection_color(&app.active_colors());
        let painted = frame
            .shapes
            .iter()
            .filter(|c| matches!(&c.shape, egui::Shape::Rect(r) if r.fill == selected_color))
            .count();
        assert!(
            painted >= 2,
            "selection paints on both Flow columns: {painted} rects"
        );
        drop(app);

        // Multi-page grid: press on the left page and release on the right page.
        let mut grid = app_with(Some(rtl_book_path()), "rtl-epub-cross-grid");
        grid.fit_window = false;
        let mut tg = next + 0.1;
        for _ in 0..5 {
            let _ = headless_frame_in(&ctx, &mut grid, view, vec![], tg);
            tg += 0.05;
        }
        grid.set_pages_per_view(2, &ctx);
        for _ in 0..5 {
            let _ = headless_frame_in(&ctx, &mut grid, view, vec![], tg);
            tg += 0.05;
        }
        assert!(grid.is_multi() && grid.last_grid.as_ref().is_some_and(|g| g.cells.len() == 2));
        let doc = grid.doc.clone().unwrap();
        let pane0 = grid_pane(&grid, 0);
        let pane1 = grid_pane(&grid, 1);
        let visible_in_cell = |pane: &PagePane| -> Vec<u32> {
            let boxes = doc.epub_text_boxes(pane.page);
            let (cw, ch) = doc.page_size(pane.page);
            boxes
                .iter()
                .filter(|b| {
                    let c = pane.screen.min
                        + egui::vec2(
                            (b.rect[0] + b.rect[2]) * 0.5 / cw * pane.screen.width(),
                            (b.rect[1] + b.rect[3]) * 0.5 / ch * pane.screen.height(),
                        );
                    pane.clip.shrink(2.0).contains(c)
                })
                .map(|b| b.canon)
                .collect()
        };
        let first = visible_in_cell(&pane0);
        let second = visible_in_cell(&pane1);
        assert!(
            first.len() >= 2 && second.len() >= 2,
            "words visible in both grid cells: {} / {}",
            first.len(),
            second.len()
        );
        let a = first[1];
        let b = second[second.len() / 2];
        assert!(b > a, "second page holds later logical words: {a} then {b}");
        let expected = doc.epub_copy_text(a, b);
        let from = epub_canon_center(&grid, &pane0, a);
        let to = epub_canon_center(&grid, &pane1, b);
        let _ = headless_drag_outputs(&ctx, &mut grid, from, to, egui::Modifiers::default(), tg);
        match grid
            .selection
            .clone()
            .expect("cross-cell grid drag selects one semantic range")
        {
            Selection::Epub(e) => {
                assert_eq!((e.start_word, e.end_word), (a, b));
                assert_eq!(e.text, expected);
            }
            other => panic!("expected EPUB selection, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&grid.data_dir);
    }

    #[test]
    fn narrow_flow_fit_keeps_five_to_eight_columns_inside_the_viewport() {
        let ctx = egui::Context::default();
        let mut app = app_with(Some(book_path()), "flow-narrow-fit");
        let view = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(268.0, 500.0));
        app.view_rect = view;
        app.settings.flow_columns = 8;
        app.settings.flow_width = 0;
        app.enter_flow(&ctx);
        app.flow_update(view, &ctx, Instant::now());
        let (columns, column_count, fit_zoom, col_w) = {
            let st = app.flow_state.as_ref().expect("Flow layout built");
            (
                st.layout.columns,
                st.layout.column_count,
                st.fit_zoom,
                st.layout.col_w,
            )
        };
        assert_eq!(columns, 8);
        assert!(
            (1..=8).contains(&column_count),
            "the short fixture needs at least one column: {column_count}"
        );
        assert!(
            fit_zoom < 0.15,
            "a 268 pt viewer needs a smaller fit than the old 15% floor: {fit_zoom}"
        );
        let total =
            8.0 * col_w * fit_zoom + 7.0 * flow_gutter_for(0) + 2.0 * app.flow_side_pad_for();
        assert!(
            total <= view.width() + 0.05,
            "fitted eight-column grid must not overflow narrow viewer: {total} vs {}",
            view.width()
        );
        let panes = app.flow_visible_panes(view, 1.0);
        assert_eq!(
            panes.len(),
            column_count,
            "every non-empty column is visible at fit"
        );
        assert!(panes.iter().all(|p| p.screen.min.x >= view.min.x - 0.01 && p.screen.max.x <= view.max.x + 0.01), "no rightmost column clipped: {:?}", panes.iter().map(|p| p.screen).collect::<Vec<_>>());
        // Reset/home uses the same fitted camera and stays in bounds.
        app.flow_reset_default_zoom(view, &ctx);
        assert!((app.zoom - fit_zoom).abs() < 1e-6);
        let _ = std::fs::remove_dir_all(&app.data_dir);
    }
}
