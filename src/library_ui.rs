//! Library browser rendered with egui.
//!
//! The UI is intentionally self-contained: it paints with the active
//! [`ThemeColors`] so it looks at home in every preset, mutates the [`Library`]
//! passed in by the app (and saves it) for metadata actions, and returns a
//! small list of [`LibraryAction`]s for things only the host can do (native
//! file dialogs, opening a book, leaving library mode).
//!
//! Performance notes:
//! * The card grid uses `ScrollArea::show_rows`, so only visible rows are
//!   instantiated, painted and checked against the file system.
//! * Covers are produced by one background worker thread (cache hit → decode
//!   `Document` cover → cache PNG). The UI thread never decodes a book.
//! * Cover textures live in a small LRU keyed by book id (capped at
//!   `MAX_TEXTURES`); missing/failed covers are remembered so they are never
//!   requested again in a loop.
//! * Repaints are requested only while cover work or a toast timer is pending.

use crate::book::Document;
use crate::library::{
    self, display_path, Library, LibraryBook, LibraryFilter, COVER_H, COVER_W, MAX_CATEGORY_CHARS,
};
use crate::theme::ThemeColors;
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Layout constants
// ---------------------------------------------------------------------------

const SIDEBAR_W: f32 = 205.0;
const MIN_CARD_W: f32 = 145.0;
const GRID_GAP: f32 = 14.0;
/// Cover width : height = 3 : 4.
const COVER_ASPECT: f32 = 4.0 / 3.0;
const TITLE_TOP_GAP: f32 = 8.0;
const TITLE_AREA_H: f32 = 35.0;
const AUTHOR_AREA_H: f32 = 20.0;
const CHIP_H: f32 = 19.0;
const CARD_BOTTOM_PAD: f32 = 5.0;
/// Reserved width for the grid's vertical scrollbar so columns stay put.
const SCROLLBAR_GUTTER: f32 = 12.0;
const MAX_TEXTURES: usize = 160;
const COVER_QUEUE_CAP: usize = 64;
const TOAST_SECS: f64 = 3.6;
const ERROR_TOAST_SECS: f64 = 6.5;
const SEARCH_CLEAR_W: f32 = 30.0;

const TITLE_SIZE: f32 = 13.5;
const AUTHOR_SIZE: f32 = 12.0;
const CHIP_SIZE: f32 = 11.0;

/// Empty-state copy for the Read view. Books land there only through the
/// explicit right-click "Add to Read" action, never by being finished.
const READ_EMPTY_TITLE: &str = "Nothing in Read yet";
const READ_EMPTY_BODY: &str = "Right-click a book and choose “Add to Read”\nto collect it here.";

// ---------------------------------------------------------------------------
// Public contract
// ---------------------------------------------------------------------------

/// Things the library UI cannot do on its own; the host app handles these.
#[derive(Clone, Debug, PartialEq)]
pub enum LibraryAction {
    /// Open this book in the reader (single click on a card / context menu).
    Open(PathBuf),
    /// Return to the document that was open before entering the library.
    BackToReader,
    /// Show the host's native "add books" dialog.
    AddBooks,
    /// Show the host's native open dialog for a library export, then call
    /// `library.import_from(path)` and report the result via `set_status` /
    /// `set_error`.
    ImportLibrary,
    /// Show the host's native save dialog, then call `library.export_to(path)`.
    ExportLibrary,
    /// User asked to turn the optional library off.
    DisableLibrary,
}

// ---------------------------------------------------------------------------
// Cover worker
// ---------------------------------------------------------------------------

struct CoverJob {
    id: String,
    path: PathBuf,
    data_dir: PathBuf,
}

struct CoverMsg {
    id: String,
    data_dir: PathBuf,
    result: Result<egui::ColorImage, String>,
}

/// Single consumer loop of the cover worker. Exits when the UI drops its
/// sender (or the UI's result receiver is gone).
fn run_cover_worker(jobs: Receiver<CoverJob>, results: Sender<CoverMsg>) {
    while let Ok(job) = jobs.recv() {
        let result = produce_cover(&job);
        let msg = CoverMsg {
            id: job.id,
            data_dir: job.data_dir,
            result,
        };
        if results.send(msg).is_err() {
            break;
        }
    }
}

/// Produce a cover image off the UI thread:
/// 1. decode a valid cached PNG if there is one (fast path),
/// 2. otherwise open the document, ask for an aspect-fit premultiplied cover
///    (at most 240x360), centre it on a transparent 240x360 canvas, save that
///    as a straight-alpha PNG in the cache (best effort) and return the
///    premultiplied pixels for direct texture upload.
fn produce_cover(job: &CoverJob) -> Result<egui::ColorImage, String> {
    if let Ok(img) = library::load_cover_png_from(&job.data_dir, &job.id) {
        let (w, h) = img.dimensions();
        if w > 0 && h > 0 {
            return Ok(egui::ColorImage::from_rgba_unmultiplied(
                [w as usize, h as usize],
                img.as_raw(),
            ));
        }
    }
    if !job.path.is_file() {
        return Err("File missing".into());
    }
    let doc = Document::open(&job.path)?;
    let Some(pm) = doc.cover_pixmap(COVER_W, COVER_H) else {
        return Err("This book has no cover image".into());
    };
    if pm.w == 0 || pm.h == 0 || pm.px.len() < pm.w * pm.h {
        return Err("Cover image is empty".into());
    }
    // The contract already fits the cover; resize defensively if a document
    // ever returns something larger than the cache canvas.
    let pm = if pm.w as u32 > COVER_W || pm.h as u32 > COVER_H {
        let scale = (COVER_W as f32 / pm.w as f32).min(COVER_H as f32 / pm.h as f32);
        let nw = ((pm.w as f32 * scale).round() as u32).clamp(1, COVER_W);
        let nh = ((pm.h as f32 * scale).round() as u32).clamp(1, COVER_H);
        crate::decode::resize(pm, nw, nh)
    } else {
        pm
    };

    let cw = COVER_W as usize;
    let ch = COVER_H as usize;
    let mut premul = vec![0u8; cw * ch * 4];
    let mut straight = vec![0u8; cw * ch * 4];
    let draw_w = pm.w.min(cw);
    let draw_h = pm.h.min(ch);
    let ox = (cw - draw_w) / 2;
    let oy = (ch - draw_h) / 2;
    for y in 0..draw_h {
        for x in 0..draw_w {
            // Pixmap::px is 0xAARRGGBB with premultiplied colour channels.
            let p = pm.px[y * pm.w + x];
            let a = (p >> 24) & 0xFF;
            let r = p & 0xFF;
            let g = (p >> 8) & 0xFF;
            let b = (p >> 16) & 0xFF;
            let dst = (oy + y) * cw + (ox + x);
            let di = dst * 4;
            premul[di] = r as u8;
            premul[di + 1] = g as u8;
            premul[di + 2] = b as u8;
            premul[di + 3] = a as u8;
            if a == 0 {
                // Fully transparent: straight alpha is undefined, keep zeros.
                continue;
            }
            straight[di] = (((r * 255 + a / 2) / a).min(255)) as u8;
            straight[di + 1] = (((g * 255 + a / 2) / a).min(255)) as u8;
            straight[di + 2] = (((b * 255 + a / 2) / a).min(255)) as u8;
            straight[di + 3] = a as u8;
        }
    }
    // Cache the PNG (straight alpha). Failure to cache must not hide the cover.
    if let Some(rgba) = image::RgbaImage::from_raw(COVER_W, COVER_H, straight) {
        let _ = library::save_cover_png_to(&job.data_dir, &job.id, &rgba);
    }
    Ok(egui::ColorImage::from_rgba_premultiplied([cw, ch], &premul))
}

// ---------------------------------------------------------------------------
// UI state
// ---------------------------------------------------------------------------

struct CachedTexture {
    handle: egui::TextureHandle,
    last_used: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Info,
    Error,
}

struct Toast {
    text: String,
    kind: ToastKind,
    /// Seconds on egui's clock. `NaN` means "not shown yet": the next frame
    /// stamps it (used by the external `set_status` / `set_error` API).
    shown_at: f64,
}

/// Stateful library screen. Kept in the app for the whole session so search,
/// filter and cached cover textures survive switching back to the reader.
pub struct LibraryUi {
    filter: LibraryFilter,
    search: String,

    textures: HashMap<String, CachedTexture>,
    pending: HashSet<String>,
    failed: HashSet<String>,
    visible_ids: HashSet<String>,
    /// Snapshot of `library.data.categories` used to build card menus without
    /// borrow conflicts while the grid is being drawn.
    all_categories: Vec<String>,
    frame: u64,
    job_tx: Option<SyncSender<CoverJob>>,
    result_rx: Option<Receiver<CoverMsg>>,
    worker_failed: bool,
    session_dir: Option<PathBuf>,

    last_time: f64,
    toast: Option<Toast>,

    categories_expanded: bool,
    adding_category: bool,
    new_category: String,
    category_error: Option<String>,
    focus_category_field: bool,

    focus_search: bool,
    confirm_delete_category: Option<String>,
    confirm_remove_book: Option<(String, String)>,
}

impl Default for LibraryUi {
    fn default() -> Self {
        Self::new()
    }
}

impl LibraryUi {
    /// Cheap constructor: no filesystem access and no worker thread yet. The
    /// data directory is discovered from `library.data_dir` on the first
    /// `show`, and the cover worker starts lazily with the first cover job.
    pub fn new() -> Self {
        Self {
            filter: LibraryFilter::All,
            search: String::new(),
            textures: HashMap::new(),
            pending: HashSet::new(),
            failed: HashSet::new(),
            visible_ids: HashSet::new(),
            all_categories: Vec::new(),
            frame: 0,
            job_tx: None,
            result_rx: None,
            worker_failed: false,
            session_dir: None,
            last_time: 0.0,
            toast: None,
            categories_expanded: true,
            adding_category: false,
            new_category: String::new(),
            category_error: None,
            focus_category_field: false,
            focus_search: false,
            confirm_delete_category: None,
            confirm_remove_book: None,
        }
    }

    /// Show an informational status message (e.g. after the host added books).
    pub fn set_status(&mut self, message: impl Into<String>) {
        let text = message.into();
        self.toast = if text.trim().is_empty() {
            None
        } else {
            Some(Toast {
                text,
                kind: ToastKind::Info,
                shown_at: f64::NAN,
            })
        };
    }

    /// Show an error message (e.g. when import/export failed in the host).
    pub fn set_error(&mut self, message: impl Into<String>) {
        let text = message.into();
        self.toast = if text.trim().is_empty() {
            None
        } else {
            Some(Toast {
                text,
                kind: ToastKind::Error,
                shown_at: f64::NAN,
            })
        };
    }

    /// Forget covers that previously failed, so visible books retry on the next
    /// frame. Optional: the UI already self-heals when a cached cover file
    /// appears on disk (e.g. written by `Library::import_from`), and this can be
    /// called by the host after replacing a missing/corrupt book file.
    #[allow(dead_code)]
    pub fn refresh_covers(&mut self) {
        self.failed.clear();
    }

    /// Custom category currently open in the sidebar, if any. Built-in views
    /// (`All`, `Recently Read`, `Favorites`, `Read`, `Deleted`) return `None`.
    /// The host uses this so "Add books" also shelves new books in the
    /// category the user is looking at.
    pub fn active_category(&self) -> Option<&str> {
        match &self.filter {
            LibraryFilter::Category(name) => Some(name.as_str()),
            _ => None,
        }
    }

    fn info(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            kind: ToastKind::Info,
            shown_at: self.last_time,
        });
    }

    fn error(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            kind: ToastKind::Error,
            shown_at: self.last_time,
        });
    }

    // ----- public entry point ---------------------------------------------

    /// Render the whole library screen into `ui`. Returns actions for the host
    /// to handle this frame.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        library: &mut Library,
        colors: &ThemeColors,
        can_return_to_reader: bool,
    ) -> Vec<LibraryAction> {
        let mut actions: Vec<LibraryAction> = Vec::new();
        self.frame = self.frame.wrapping_add(1);
        self.last_time = ui.input(|i| i.time);
        let now = self.last_time;

        self.sync_session(library);
        self.poll_covers(ui.ctx(), library);
        self.validate(library);
        if let Some(t) = &mut self.toast {
            if t.shown_at.is_nan() {
                t.shown_at = now;
            }
        }
        if let Some(t) = &self.toast {
            let life = if t.kind == ToastKind::Error {
                ERROR_TOAST_SECS
            } else {
                TOAST_SECS
            };
            let elapsed = now - t.shown_at;
            if elapsed < 0.0 || elapsed > life {
                self.toast = None;
            }
        }
        self.visible_ids.clear();
        self.all_categories = library.data.categories.clone();

        let outer = ui.max_rect();
        // `Ui::style()` hands out an `Arc<Style>`; clone the style itself so we
        // can install theme-derived visuals on our own subtree only.
        let mut style: egui::Style = (**ui.style()).clone();
        apply_theme(&mut style, colors);
        ui.set_style(style.clone());
        ui.painter()
            .rect_filled(outer, egui::CornerRadius::ZERO, col(colors.app_bg));

        egui::SidePanel::left(egui::Id::new("ketab-library-sidebar"))
            .resizable(false)
            .exact_width(SIDEBAR_W)
            .frame(
                egui::Frame::NONE
                    .fill(col(colors.chrome))
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 12,
                        top: 14,
                        bottom: 12,
                    }),
            )
            .show_inside(ui, |ui| {
                self.sidebar(ui, library, colors, &mut actions);
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(col(colors.app_bg))
                    .inner_margin(egui::Margin {
                        left: 18,
                        right: 18,
                        top: 14,
                        bottom: 12,
                    }),
            )
            .show_inside(ui, |ui| {
                self.main(ui, library, colors, can_return_to_reader, &mut actions);
            });

        // Hairline between sidebar and content, matching the theme.
        let sep = tint(colors.text, if colors.is_dark() { 26 } else { 18 });
        ui.painter().vline(
            outer.min.x + SIDEBAR_W,
            outer.min.y..=outer.max.y,
            egui::Stroke::new(1.0_f32, sep),
        );

        self.evict_textures();
        self.paint_toast(ui, colors, outer, now);
        self.handle_modals(ui, library, colors, &style, outer);

        // Poll the worker while jobs are in flight; stop asking for repaints
        // as soon as everything visible is resolved.
        if !self.pending.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_millis(40));
        }

        actions
    }

    fn sync_session(&mut self, library: &Library) {
        if self.session_dir.as_ref() != Some(&library.data_dir) {
            self.session_dir = Some(library.data_dir.clone());
            self.textures.clear();
            self.pending.clear();
            self.failed.clear();
        }
    }

    fn validate(&mut self, library: &Library) {
        if let LibraryFilter::Category(name) = &self.filter {
            if !library.data.has_category(name) {
                self.filter = LibraryFilter::All;
            }
        }
        if let Some((id, _)) = &self.confirm_remove_book {
            if library.find(id).is_none() {
                self.confirm_remove_book = None;
            }
        }
        if let Some(name) = &self.confirm_delete_category {
            if !library.data.has_category(name) {
                self.confirm_delete_category = None;
            }
        }
    }

    fn poll_covers(&mut self, ctx: &egui::Context, library: &Library) {
        let mut incoming: Vec<CoverMsg> = Vec::new();
        if let Some(rx) = &self.result_rx {
            while let Ok(msg) = rx.try_recv() {
                incoming.push(msg);
            }
        }
        for msg in incoming {
            // Ignore late results from a previous data directory / session.
            if msg.data_dir != library.data_dir {
                continue;
            }
            self.pending.remove(&msg.id);
            match msg.result {
                Ok(image) => {
                    let handle = ctx.load_texture(
                        format!("ketab-cover-{}", msg.id),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.textures.insert(
                        msg.id.clone(),
                        CachedTexture {
                            handle,
                            last_used: self.frame,
                        },
                    );
                    self.failed.remove(&msg.id);
                }
                Err(_) => {
                    self.failed.insert(msg.id);
                }
            }
        }
    }

    fn ensure_worker(&mut self) {
        if self.job_tx.is_some() || self.worker_failed {
            return;
        }
        let (job_tx, job_rx) = mpsc::sync_channel::<CoverJob>(COVER_QUEUE_CAP);
        let (res_tx, res_rx) = mpsc::channel::<CoverMsg>();
        let spawned = std::thread::Builder::new()
            .name("ketab-cover-worker".into())
            .spawn(move || run_cover_worker(job_rx, res_tx));
        if spawned.is_ok() {
            self.job_tx = Some(job_tx);
            self.result_rx = Some(res_rx);
        } else {
            // No thread available: keep showing placeholders, never retry.
            self.worker_failed = true;
            self.job_tx = None;
            self.result_rx = None;
        }
    }

    fn request_cover(&mut self, id: &str, path: &Path, data_dir: &Path) {
        if self.worker_failed
            || self.pending.contains(id)
            || self.failed.contains(id)
            || self.textures.contains_key(id)
        {
            return;
        }
        self.ensure_worker();
        let job = CoverJob {
            id: id.to_string(),
            path: path.to_path_buf(),
            data_dir: data_dir.to_path_buf(),
        };
        let sent = match &self.job_tx {
            Some(tx) => Some(tx.try_send(job)),
            None => None,
        };
        match sent {
            Some(Ok(())) => {
                self.pending.insert(id.to_string());
            }
            Some(Err(TrySendError::Full(_))) => {
                // Queue saturated: the pending set is non-empty, so another
                // frame is already scheduled and this card will retry then.
            }
            Some(Err(TrySendError::Disconnected(_))) | None => {
                self.worker_failed = true;
                self.job_tx = None;
                self.result_rx = None;
            }
        }
    }

    fn evict_textures(&mut self) {
        while self.textures.len() > MAX_TEXTURES {
            let victim = self
                .textures
                .iter()
                .filter(|(id, _)| !self.visible_ids.contains(*id))
                .min_by_key(|(_, tex)| tex.last_used)
                .map(|(id, _)| id.clone());
            match victim {
                Some(id) => {
                    self.textures.remove(&id);
                }
                None => break, // everything cached is on screen
            }
        }
    }

    // ----- sidebar ---------------------------------------------------------

    fn sidebar(
        &mut self,
        ui: &mut egui::Ui,
        library: &mut Library,
        colors: &ThemeColors,
        actions: &mut Vec<LibraryAction>,
    ) {
        let _ = actions;
        let counts = SidebarCounts::compute(library);
        let dark = colors.is_dark();

        // Brand header.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 9.0;
            let (mark_rect, _) =
                ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
            paint_brand_mark(ui.painter(), mark_rect, colors);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(
                    egui::RichText::new("Ketab")
                        .size(15.0)
                        .color(col(colors.text)),
                );
                ui.label(
                    egui::RichText::new("Personal library")
                        .size(10.5)
                        .color(col(colors.muted)),
                );
            });
        });
        ui.add_space(14.0);

        egui::ScrollArea::vertical()
            .id_salt("ketab-lib-sidebar-scroll")
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 2.0);

                if nav_row(ui, colors, NavIcon::All, "All", counts.all, self.filter == LibraryFilter::All).clicked() {
                    self.filter = LibraryFilter::All;
                    self.focus_search = false;
                }
                if nav_row(ui, colors, NavIcon::Recent, "Recently Read", counts.recent, self.filter == LibraryFilter::RecentlyRead).clicked() {
                    self.filter = LibraryFilter::RecentlyRead;
                }
                if nav_row(ui, colors, NavIcon::Favorite, "Favorites", counts.favorites, self.filter == LibraryFilter::Favorites).clicked() {
                    self.filter = LibraryFilter::Favorites;
                }

                ui.add_space(8.0);
                if categories_header(ui, colors, self.categories_expanded).clicked() {
                    self.categories_expanded = !self.categories_expanded;
                }

                if self.categories_expanded {
                    let categories = library.data.categories.clone();
                    for name in &categories {
                        let selected = matches!(&self.filter, LibraryFilter::Category(current) if current == name);
                        let (row_clicked, delete_clicked) = category_row(ui, colors, name, counts.category(name), selected);
                        if delete_clicked {
                            self.confirm_delete_category = Some(name.clone());
                        } else if row_clicked {
                            self.filter = LibraryFilter::Category(name.clone());
                        }
                    }
                    if categories.is_empty() {
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("No categories yet. Create one to group books your way.")
                                    .size(11.0)
                                    .color(tint(colors.muted, 210)),
                            )
                            .wrap(),
                        );
                        ui.add_space(2.0);
                    }

                    // "+ Add new category" → inline editor.
                    if !self.adding_category {
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::click());
                        let hovered = resp.hovered();
                        let painter = ui.painter();
                        if hovered {
                            painter.rect_filled(rect, egui::CornerRadius::same(8), tint(colors.text, if dark { 20 } else { 12 }));
                        }
                        let fg = if hovered { col(colors.accent) } else { col(colors.muted) };
                        let label = ellipsize(painter, "+ Add new category", egui::FontId::proportional(13.0), rect.width() - 24.0);
                        painter.text(egui::pos2(rect.left() + 12.0, rect.center().y), egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(13.0), fg);
                        if hovered {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            self.adding_category = true;
                            self.new_category.clear();
                            self.category_error = None;
                            self.focus_category_field = true;
                        }
                    } else {
                        self.category_editor(ui, library, colors);
                    }
                }

                ui.add_space(10.0);
                let line = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 1.0));
                ui.painter().rect_filled(line, egui::CornerRadius::ZERO, tint(colors.text, if dark { 22 } else { 14 }));
                ui.add_space(9.0);

                if nav_row(ui, colors, NavIcon::Read, "Read", counts.read, self.filter == LibraryFilter::Read).clicked() {
                    self.filter = LibraryFilter::Read;
                }
                if nav_row(ui, colors, NavIcon::Deleted, "Deleted", counts.deleted, self.filter == LibraryFilter::Deleted).clicked() {
                    self.filter = LibraryFilter::Deleted;
                }
            });
    }

    fn category_editor(&mut self, ui: &mut egui::Ui, library: &mut Library, colors: &ThemeColors) {
        ui.add_space(3.0);
        let input_id = ui.id().with("ketab-lib-new-category");
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.new_category)
                .id(input_id)
                .hint_text(
                    egui::RichText::new("Category name")
                        .size(12.5)
                        .color(tint(colors.muted, 170)),
                )
                .desired_width(ui.available_width())
                .char_limit(MAX_CATEGORY_CHARS)
                .margin(egui::Margin::symmetric(8, 6))
                .font(egui::FontId::proportional(13.0)),
        );
        if self.focus_category_field {
            field.request_focus();
            self.focus_category_field = false;
        }
        let enter = (field.lost_focus() || field.has_focus())
            && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let escape = (field.has_focus() || field.lost_focus())
            && ui.input(|i| i.key_pressed(egui::Key::Escape));

        let trimmed = self.new_category.trim();
        let valid = !trimmed.is_empty() && trimmed.chars().count() <= MAX_CATEGORY_CHARS;
        let mut submit = enter;
        let mut cancel = escape;

        ui.add_space(5.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            // "+ Add" is only offered for a syntactically valid name; duplicates
            // and other rejections are reported by the backend below.
            if valid {
                let on = on_color(colors.accent);
                let add = egui::Button::new(egui::RichText::new("+ Add").size(12.5).color(on))
                    .fill(col(colors.accent))
                    .stroke(egui::Stroke::NONE)
                    .corner_radius(egui::CornerRadius::same(6))
                    .min_size(egui::vec2(0.0, 26.0));
                if ui.add(add).clicked() {
                    submit = true;
                }
            }
            let cancel_btn = egui::Button::new(
                egui::RichText::new("Cancel")
                    .size(12.5)
                    .color(col(colors.muted)),
            )
            .frame(false)
            .corner_radius(egui::CornerRadius::same(6))
            .min_size(egui::vec2(0.0, 26.0));
            if ui.add(cancel_btn).clicked() {
                cancel = true;
            }
        });
        if let Some(err) = &self.category_error {
            ui.add_space(3.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(err)
                        .size(11.5)
                        .color(danger_text(colors)),
                )
                .wrap(),
            );
        }
        if cancel {
            self.adding_category = false;
            self.new_category.clear();
            self.category_error = None;
        } else if submit {
            self.submit_new_category(library);
        }
    }

    fn submit_new_category(&mut self, library: &mut Library) {
        let name = self.new_category.clone();
        match library.add_category(&name) {
            Ok(stored) => {
                self.adding_category = false;
                self.new_category.clear();
                self.category_error = None;
                self.categories_expanded = true;
                self.filter = LibraryFilter::Category(stored.clone());
                match library.save() {
                    Ok(()) => self.info(format!("Category “{stored}” created.")),
                    Err(e) => self.error(format!("Couldn’t save your library: {e}")),
                }
            }
            Err(e) => {
                self.category_error = Some(e);
                self.focus_category_field = true;
            }
        }
    }

    // ----- main column -----------------------------------------------------

    fn main(
        &mut self,
        ui: &mut egui::Ui,
        library: &mut Library,
        colors: &ThemeColors,
        can_return_to_reader: bool,
        actions: &mut Vec<LibraryAction>,
    ) {
        let visible = library.visible_books(&self.filter, &self.search);
        let total_all = library.count_for(&LibraryFilter::All);
        let search_active = !self.search.trim().is_empty();
        let filtered = self.filter != LibraryFilter::All || search_active;
        let count_text = if filtered {
            format!(
                "{} of {} {}",
                visible.len(),
                total_all,
                if total_all == 1 { "book" } else { "books" }
            )
        } else {
            format!(
                "{} {}",
                total_all,
                if total_all == 1 { "book" } else { "books" }
            )
        };

        // Title row: heading + count.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 9.0;
            ui.label(
                egui::RichText::new("Library")
                    .size(24.0)
                    .color(col(colors.text)),
            );
            ui.add_space(1.0);
            ui.label(
                egui::RichText::new(&count_text)
                    .size(12.5)
                    .color(col(colors.muted)),
            );
        });
        ui.add_space(9.0);

        // Toolbar: search first, then actions, wrapping on narrow windows.
        let avail = ui.available_width();
        let narrow = avail < 640.0;
        let search_w = if narrow {
            (avail - SEARCH_CLEAR_W - 10.0).max(140.0)
        } else {
            250.0
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 7.0);
            let search_id = ui.id().with("ketab-library-search");
            let search_resp = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .id(search_id)
                    .hint_text(egui::RichText::new("Search by title or author").size(13.0).color(tint(colors.muted, 185)))
                    .desired_width(search_w)
                    .margin(egui::Margin::symmetric(10, 7))
                    .font(egui::FontId::proportional(13.5)),
            );
            if self.focus_search {
                search_resp.request_focus();
                self.focus_search = false;
            }
            // Clear button is always kept on the same row as the field.
            if !self.search.is_empty() {
                let clear = ui.add_sized(
                    [SEARCH_CLEAR_W, 32.0],
                    egui::Button::new(egui::RichText::new("×").size(17.0).color(col(colors.muted)))
                        .fill(col(mix(colors.card, colors.app_bg, 0.35)))
                        .stroke(egui::Stroke::new(1.0_f32, border_color(colors)))
                        .corner_radius(egui::CornerRadius::same(8)),
                );
                if clear.on_hover_text("Clear search").clicked() {
                    self.search.clear();
                    self.focus_search = true;
                }
            }
            if ui
                .add(primary_button("+ Add books", colors))
                .on_hover_text("Add PDF, EPUB, comic or image files to your library")
                .clicked()
            {
                actions.push(LibraryAction::AddBooks);
            }
            if ui
                .add(secondary_button("Import", colors))
                .on_hover_text("Merge books, categories, covers and progress from a Ketab library export")
                .clicked()
            {
                actions.push(LibraryAction::ImportLibrary);
            }
            if ui
                .add(secondary_button("Export", colors))
                .on_hover_text("Save your library, covers and reading progress to a portable file")
                .clicked()
            {
                actions.push(LibraryAction::ExportLibrary);
            }
            if can_return_to_reader
                && ui
                    .add(secondary_button("Reader", colors))
                    .on_hover_text("Back to the book you were reading")
                    .clicked()
            {
                actions.push(LibraryAction::BackToReader);
            }
            if link_button(ui, "Turn off library", colors)
                .on_hover_text("Hide the library and return to the plain reader. Your books, files and progress are kept.")
                .clicked()
            {
                actions.push(LibraryAction::DisableLibrary);
            }
        });
        ui.add_space(12.0);

        let avail_h = ui.available_height().max(60.0);
        if visible.is_empty() {
            self.empty_screen(ui, library, colors, search_active, actions);
            return;
        }

        // Responsive grid math: as many columns as fit with MIN_CARD_W, then
        // share the leftover width evenly so cards stay around 145–190 px.
        let inner_w = (ui.available_width() - SCROLLBAR_GUTTER).max(MIN_CARD_W);
        let cols = (((inner_w + GRID_GAP) / (MIN_CARD_W + GRID_GAP)).floor() as usize).max(1);
        let card_w = ((inner_w - GRID_GAP * (cols as f32 - 1.0)) / cols as f32)
            .floor()
            .max(MIN_CARD_W);
        let cover_h = (card_w * COVER_ASPECT).round();
        let row_h =
            cover_h + TITLE_TOP_GAP + TITLE_AREA_H + AUTHOR_AREA_H + CHIP_H + CARD_BOTTOM_PAD;
        let rows = visible.len().div_ceil(cols);
        let cards = &library.data.books;
        let data_dir = library.data_dir.clone();
        let mut pending_ops: Vec<LibraryOp> = Vec::new();

        egui::ScrollArea::vertical()
            .id_salt("ketab-library-grid")
            .auto_shrink([false, false])
            .max_height(avail_h)
            .show_rows(ui, row_h, rows, |ui, row_range| {
                for row in row_range {
                    let (row_rect, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), row_h),
                        egui::Sense::hover(),
                    );
                    for column in 0..cols {
                        let slot = row * cols + column;
                        if slot >= visible.len() {
                            break;
                        }
                        let book = &cards[visible[slot]];
                        let card_rect = egui::Rect::from_min_size(
                            egui::pos2(
                                row_rect.left() + column as f32 * (card_w + GRID_GAP),
                                row_rect.top(),
                            ),
                            egui::vec2(card_w, row_h),
                        );
                        self.card(
                            ui,
                            colors,
                            &data_dir,
                            book,
                            card_rect,
                            card_w,
                            cover_h,
                            &mut pending_ops,
                            actions,
                        );
                    }
                }
            });

        if !pending_ops.is_empty() {
            self.apply_ops(library, pending_ops);
        }
    }

    fn empty_screen(
        &mut self,
        ui: &mut egui::Ui,
        library: &Library,
        colors: &ThemeColors,
        search_active: bool,
        actions: &mut Vec<LibraryAction>,
    ) {
        const BOOK_ICON: NavIcon = NavIcon::Book;
        let no_books = library.data.books.is_empty();
        let mut title = String::new();
        let mut body = String::new();
        let mut icon = BOOK_ICON;
        let mut buttons: Vec<EmptyButton> = Vec::new();

        if no_books {
            title.push_str("Your library is empty");
            body.push_str("Add PDFs, EPUBs, comics or images to\nkeep them in one place. Nothing leaves this PC.");
            buttons.push(EmptyButton {
                label: "+ Add books",
                style: ButtonStyle::Primary,
                action: EmptyAction::AddBooks,
            });
            buttons.push(EmptyButton {
                label: "Import a library export…",
                style: ButtonStyle::Subtle,
                action: EmptyAction::Import,
            });
        } else if search_active {
            let query = self.search.trim();
            let shown: String = if query.chars().count() > 34 {
                format!("{}…", query.chars().take(33).collect::<String>())
            } else {
                query.to_string()
            };
            icon = NavIcon::Search;
            title.push_str("No books found");
            body = format!("Nothing matches “{shown}” here.\nTry fewer or different words, or clear the search.");
            buttons.push(EmptyButton {
                label: "Clear search",
                style: ButtonStyle::Primary,
                action: EmptyAction::ClearSearch,
            });
        } else {
            let filter = self.filter.clone();
            match filter {
                LibraryFilter::All => {
                    // No search, nothing visible, yet the library is not empty:
                    // every remaining book sits in Deleted.
                    title.push_str("No books on your shelves");
                    body.push_str("All of your books are in Deleted right now.\nRestore them or add something new.");
                    buttons.push(EmptyButton {
                        label: "+ Add books",
                        style: ButtonStyle::Primary,
                        action: EmptyAction::AddBooks,
                    });
                    buttons.push(EmptyButton {
                        label: "View Deleted",
                        style: ButtonStyle::Secondary,
                        action: EmptyAction::ShowDeleted,
                    });
                }
                LibraryFilter::RecentlyRead => {
                    icon = NavIcon::Recent;
                    title.push_str("Nothing read yet");
                    body.push_str(
                        "Books you open from your library will show up here,\nnewest first.",
                    );
                    buttons.push(EmptyButton {
                        label: "Browse all books",
                        style: ButtonStyle::Secondary,
                        action: EmptyAction::ShowAll,
                    });
                }
                LibraryFilter::Favorites => {
                    icon = NavIcon::Favorite;
                    title.push_str("No favorites yet");
                    body.push_str("Right-click any book and choose\n“Add to favorites” to keep it handy here.");
                    buttons.push(EmptyButton {
                        label: "Browse all books",
                        style: ButtonStyle::Secondary,
                        action: EmptyAction::ShowAll,
                    });
                }
                LibraryFilter::Read => {
                    icon = NavIcon::Read;
                    title.push_str(READ_EMPTY_TITLE);
                    body.push_str(READ_EMPTY_BODY);
                    buttons.push(EmptyButton {
                        label: "Browse all books",
                        style: ButtonStyle::Secondary,
                        action: EmptyAction::ShowAll,
                    });
                }
                LibraryFilter::Deleted => {
                    icon = NavIcon::Deleted;
                    title.push_str("Deleted is empty");
                    body.push_str(
                        "Books you move to Deleted appear here.\nYou can restore them at any time.",
                    );
                }
                LibraryFilter::Category(name) => {
                    icon = NavIcon::Folder;
                    title = format!("“{name}” is empty");
                    body.push_str(
                        "Right-click any book and tick this category\nto put it on this shelf.",
                    );
                    buttons.push(EmptyButton {
                        label: "Browse all books",
                        style: ButtonStyle::Secondary,
                        action: EmptyAction::ShowAll,
                    });
                }
            }
        }

        if let Some(action) = draw_empty(ui, colors, icon, &title, &body, &buttons) {
            match action {
                EmptyAction::AddBooks => actions.push(LibraryAction::AddBooks),
                EmptyAction::Import => actions.push(LibraryAction::ImportLibrary),
                EmptyAction::ClearSearch => {
                    self.search.clear();
                    self.focus_search = true;
                }
                EmptyAction::ShowAll => self.filter = LibraryFilter::All,
                EmptyAction::ShowDeleted => self.filter = LibraryFilter::Deleted,
            }
        }
    }

    // ----- book card -------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn card(
        &mut self,
        ui: &mut egui::Ui,
        colors: &ThemeColors,
        data_dir: &Path,
        book: &LibraryBook,
        card_rect: egui::Rect,
        card_w: f32,
        cover_h: f32,
        pending: &mut Vec<LibraryOp>,
        actions: &mut Vec<LibraryAction>,
    ) {
        let dark = colors.is_dark();
        let id = book.id.clone();
        let exists = book.path.is_file();
        self.visible_ids.insert(id.clone());

        // Self-heal: a cover that failed earlier may have appeared on disk
        // since (for example an embedded cover written by a library import).
        if exists
            && self.failed.contains(&id)
            && library::cover_cache_path_in(data_dir, &id).is_file()
        {
            self.failed.remove(&id);
        }

        // Resolve a cached texture (touch for LRU) or queue the cover worker.
        let tex: Option<egui::TextureHandle> = if exists {
            match self.textures.get_mut(&id) {
                Some(entry) => {
                    entry.last_used = self.frame;
                    Some(entry.handle.clone())
                }
                None => None,
            }
        } else {
            None
        };
        if exists
            && tex.is_none()
            && !self.worker_failed
            && !self.pending.contains(&id)
            && !self.failed.contains(&id)
        {
            let path = book.path.clone();
            self.request_cover(&id, &path, data_dir);
        }

        // Snapshot what the context menu needs so it can be built without
        // holding any borrow of the library.
        let title = book.title.clone();
        let path = book.path.clone();
        let favorite = book.favorite;
        let read = book.read;
        let deleted = book.deleted;
        let book_cats: Vec<String> = book.categories.clone();
        let all_cats: Vec<String> = self.all_categories.clone();
        let remove_from_cat: Option<String> = match &self.filter {
            LibraryFilter::Category(name) if book_cats.iter().any(|c| c == name) => {
                Some(name.clone())
            }
            _ => None,
        };

        // Whole card is one click target; right click opens the context menu.
        let resp = ui.allocate_rect(card_rect, egui::Sense::click());
        let hovered = resp.hovered();
        let clicked = resp.clicked() && exists;
        let painter = ui.painter();

        // Hover backdrop (expanded into the grid gap, painted before artwork).
        if hovered {
            let hover_rect = egui::Rect::from_min_max(
                card_rect.min - egui::vec2(7.0, 7.0),
                card_rect.max + egui::vec2(7.0, 2.0),
            );
            painter.rect_filled(
                hover_rect,
                egui::CornerRadius::same(12),
                col(mix(
                    colors.app_bg,
                    colors.card,
                    if dark { 0.62 } else { 0.84 },
                )),
            );
            if exists {
                painter.rect_stroke(
                    hover_rect,
                    egui::CornerRadius::same(12),
                    egui::Stroke::new(1.0_f32, tint(colors.accent, if dark { 54 } else { 34 })),
                    egui::StrokeKind::Inside,
                );
            }
        }

        // ----- cover -------------------------------------------------------
        let cover_rect = egui::Rect::from_min_size(card_rect.min, egui::vec2(card_w, cover_h));
        let radius = egui::CornerRadius::same(8);
        painter.add(
            egui::Shadow {
                offset: [0, 4],
                blur: 12,
                spread: 0,
                color: egui::Color32::from_black_alpha(if dark { 100 } else { 38 }),
            }
            .as_shape(cover_rect, radius),
        );
        let placeholder_rgb = mix(colors.card, colors.muted, if dark { 0.16 } else { 0.22 });
        painter.rect_filled(cover_rect, radius, col(placeholder_rgb));

        if let (true, Some(tex)) = (exists, tex.as_ref()) {
            let tex_size = tex.size_vec2();
            if tex_size.x > 0.0 && tex_size.y > 0.0 {
                // Contain: 240x360 cache PNGs fill the 3:4 area exactly; odd
                // imported covers keep their aspect ratio over the placeholder.
                let s = (cover_rect.width() / tex_size.x).min(cover_rect.height() / tex_size.y);
                let fit = egui::vec2(tex_size.x * s, tex_size.y * s);
                let fit_rect = egui::Rect::from_center_size(cover_rect.center(), fit);
                egui::Image::new(egui::load::SizedTexture::new(tex.id(), fit))
                    .corner_radius(radius)
                    .paint_at(ui, fit_rect);
            }
        } else {
            let icon_col = tint(mix(colors.muted, colors.text, 0.18), 185);
            paint_icon(painter, NavIcon::Book, cover_rect.center(), 38.0, icon_col);
        }

        if !exists {
            painter.rect_stroke(
                cover_rect,
                radius,
                egui::Stroke::new(1.4_f32, danger_fill(colors)),
                egui::StrokeKind::Inside,
            );
            let dcol = danger_fill(colors);
            let pill_w = (cover_rect.width() - 22.0).clamp(86.0, 122.0);
            let pill = egui::Rect::from_center_size(
                egui::pos2(cover_rect.center().x, cover_rect.bottom() - 19.0),
                egui::vec2(pill_w, 25.0),
            );
            painter.rect_filled(pill, egui::CornerRadius::same(7), dcol);
            painter.text(
                pill.center(),
                egui::Align2::CENTER_CENTER,
                "File missing",
                egui::FontId::proportional(12.0),
                egui::Color32::WHITE,
            );
        }

        // ----- title (max two lines, ellipsised) ----------------------------
        let title_y = cover_rect.bottom() + TITLE_TOP_GAP;
        let title_color = if exists {
            col(colors.text)
        } else {
            col(colors.muted)
        };
        let title_galley = layout_clamped(
            ui,
            &title,
            egui::FontId::proportional(TITLE_SIZE),
            title_color,
            card_w,
            2,
        );
        painter.galley(
            egui::pos2(card_rect.left(), title_y),
            title_galley,
            title_color,
        );

        // ----- author (single line) -----------------------------------------
        let author_y = title_y + TITLE_AREA_H;
        let author_text = ellipsize(
            painter,
            book.author_display(),
            egui::FontId::proportional(AUTHOR_SIZE),
            card_w,
        );
        painter.text(
            egui::pos2(card_rect.left(), author_y + 1.0),
            egui::Align2::LEFT_TOP,
            author_text,
            egui::FontId::proportional(AUTHOR_SIZE),
            col(colors.muted),
        );

        // ----- status chips --------------------------------------------------
        let chip_y = author_y + AUTHOR_AREA_H;
        let chip_right = card_rect.right() + 0.5;
        let mut cx = card_rect.left();
        if exists {
            if favorite {
                cx = draw_chip(
                    painter,
                    cx,
                    chip_y,
                    chip_right,
                    "Favorite",
                    col(colors.accent),
                    tint(colors.accent, if dark { 40 } else { 28 }),
                    Some(NavIcon::Favorite),
                );
            }
            if read {
                let sc = success_rgb(colors);
                cx = draw_chip(
                    painter,
                    cx,
                    chip_y,
                    chip_right,
                    "Read",
                    col(sc),
                    tint(sc, if dark { 44 } else { 28 }),
                    Some(NavIcon::Check),
                );
            } else if book.last_read_at.is_some() {
                let label = if book.progress_total > 0 {
                    let pct = (book.progress_fraction() * 100.0).round().clamp(1.0, 100.0) as u32;
                    format!("{pct}%")
                } else {
                    "Reading".to_string()
                };
                cx = draw_chip(
                    painter,
                    cx,
                    chip_y,
                    chip_right,
                    &label,
                    col(colors.accent),
                    tint(colors.accent, if dark { 34 } else { 22 }),
                    Some(NavIcon::Recent),
                );
            }
            let kind = book.kind.to_uppercase();
            if !kind.is_empty() {
                let _ = draw_chip(
                    painter,
                    cx,
                    chip_y,
                    chip_right,
                    &kind,
                    col(colors.muted),
                    tint(colors.text, if dark { 22 } else { 14 }),
                    None,
                );
            }
        }

        // ----- context menu ---------------------------------------------------
        resp.context_menu(|ui| {
            ui.set_min_width(196.0);
            if ui.add_enabled(exists, egui::Button::new("Open book")).clicked() {
                actions.push(LibraryAction::Open(path.clone()));
                ui.close_menu();
            }
            if !exists {
                ui.add_enabled(false, egui::Button::new("File missing — cannot open").frame(false));
            }
            ui.separator();
            if ui.button(if favorite { "Remove from favorites" } else { "Add to favorites" }).clicked() {
                pending.push(LibraryOp::ToggleFavorite { id: id.clone(), title: title.clone() });
                ui.close_menu();
            }
            // The ONLY control that changes `LibraryBook::read`: the user has to
            // right-click a card and explicitly add it to (or remove it from)
            // the Read shelf. Opening a book or reading to the end never does.
            if ui
                .button(read_toggle_label(read))
                .on_hover_text(if read {
                    "Remove this book from the Read shelf. Your reading progress is kept."
                } else {
                    "Add this book to the Read shelf. Reading to the end does not do this automatically."
                })
                .clicked()
            {
                pending.push(LibraryOp::SetRead { id: id.clone(), title: title.clone(), read: !read });
                ui.close_menu();
            }
            ui.separator();
            ui.label(egui::RichText::new("CATEGORIES").size(10.0).color(col(colors.muted)));
            if all_cats.is_empty() {
                ui.add_enabled(false, egui::Button::new("No categories yet — add one in the sidebar").frame(false));
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("ketab-lib-menu-categories")
                    .max_height(170.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        for category in &all_cats {
                            let mut checked = book_cats.iter().any(|c| c == category);
                            if ui.checkbox(&mut checked, category).changed() {
                                pending.push(LibraryOp::SetCategory {
                                    id: id.clone(),
                                    category: category.clone(),
                                    on: checked,
                                    title: title.clone(),
                                });
                            }
                        }
                    });
            }
            if let Some(cat) = &remove_from_cat {
                if ui.button(format!("Remove from “{cat}”")).clicked() {
                    pending.push(LibraryOp::SetCategory { id: id.clone(), category: cat.clone(), on: false, title: title.clone() });
                    ui.close_menu();
                }
            }
            ui.separator();
            if deleted {
                if ui.button("Restore").clicked() {
                    pending.push(LibraryOp::Restore { id: id.clone(), title: title.clone() });
                    ui.close_menu();
                }
            } else if ui.button("Move to Deleted").clicked() {
                pending.push(LibraryOp::SoftDelete { id: id.clone(), title: title.clone() });
                ui.close_menu();
            }
            let remove_label = if deleted { "Remove permanently…" } else { "Remove from library…" };
            if ui
                .add(egui::Button::new(egui::RichText::new(remove_label).size(13.5).color(danger_text(colors))))
                .on_hover_text("Removes the library entry and its cached cover. Your book file is never deleted.")
                .clicked()
            {
                pending.push(LibraryOp::RequestRemove { id: id.clone(), title: title.clone() });
                ui.close_menu();
            }
        });

        if !exists {
            let tip = format!(
                "File missing:\n{}\nReconnect the file, or remove this entry from your library.",
                display_path(&path)
            );
            resp.on_hover_text(tip);
        } else if clicked {
            actions.push(LibraryAction::Open(path));
        }
    }

    fn apply_ops(&mut self, library: &mut Library, ops: Vec<LibraryOp>) {
        let mut changed = false;
        let mut message: Option<String> = None;
        for op in ops {
            match op {
                LibraryOp::ToggleFavorite { id, title } => {
                    if let Some(on) = library.toggle_favorite(&id) {
                        changed = true;
                        message = Some(if on {
                            format!("Added “{title}” to favorites.")
                        } else {
                            format!("Removed “{title}” from favorites.")
                        });
                    }
                }
                LibraryOp::SetRead { id, title, read } => {
                    if library.set_read(&id, read) {
                        changed = true;
                        message = Some(read_toggle_message(&title, read));
                    }
                }
                LibraryOp::SetCategory {
                    id,
                    category,
                    on,
                    title,
                } => {
                    if library.set_book_category(&id, &category, on) {
                        changed = true;
                        message = Some(if on {
                            format!("Added “{title}” to {category}.")
                        } else {
                            format!("Removed “{title}” from {category}.")
                        });
                    }
                }
                LibraryOp::SoftDelete { id, title } => {
                    if library.soft_delete(&id) {
                        changed = true;
                        message = Some(format!(
                            "Moved “{title}” to Deleted. You can restore it any time."
                        ));
                    }
                }
                LibraryOp::Restore { id, title } => {
                    if library.restore(&id) {
                        changed = true;
                        message = Some(format!("Restored “{title}” to your library."));
                    }
                }
                LibraryOp::RequestRemove { id, title } => {
                    self.confirm_remove_book = Some((id, title));
                }
            }
        }
        if changed {
            match library.save() {
                Ok(()) => {
                    if let Some(text) = message {
                        self.info(text);
                    }
                }
                Err(e) => self.error(format!("Couldn’t save your library: {e}")),
            }
        }
    }

    // ----- overlay: toast + confirmation dialogs ---------------------------

    fn paint_toast(&mut self, ui: &egui::Ui, colors: &ThemeColors, outer: egui::Rect, now: f64) {
        let Some((text, kind, shown_at)) = self
            .toast
            .as_ref()
            .map(|t| (t.text.clone(), t.kind, t.shown_at))
        else {
            return;
        };
        let life = if kind == ToastKind::Error {
            ERROR_TOAST_SECS
        } else {
            TOAST_SECS
        };
        let elapsed = now - shown_at;
        if !elapsed.is_finite() || elapsed < 0.0 || elapsed > life {
            return;
        }
        let dark = colors.is_dark();
        let main_left = outer.left() + SIDEBAR_W + 18.0;
        let main_right = outer.right() - 18.0;
        let max_text_w = (main_right - main_left - 64.0).clamp(140.0, 480.0);
        let painter = ui.painter();
        let text_color = if kind == ToastKind::Error {
            danger_text(colors)
        } else {
            col(colors.text)
        };
        let galley = painter.layout(
            text,
            egui::FontId::proportional(13.0),
            text_color,
            max_text_w,
        );
        let pad_x = 14.0;
        let pad_y = 10.0;
        let icon_w = 24.0;
        let w = (galley.size().x + icon_w + pad_x * 2.0)
            .max(150.0)
            .min(main_right - main_left);
        let h = galley.size().y + pad_y * 2.0;
        let center_x = (main_left + main_right) * 0.5;
        let rect = egui::Rect::from_min_size(
            egui::pos2(center_x - w * 0.5, outer.bottom() - 16.0 - h),
            egui::vec2(w, h),
        );
        painter.rect_filled(
            rect.translate(egui::vec2(0.0, 3.0)),
            egui::CornerRadius::same(12),
            egui::Color32::from_black_alpha(if dark { 80 } else { 26 }),
        );
        painter.rect_filled(rect, egui::CornerRadius::same(12), col(colors.card));
        let border = if kind == ToastKind::Error {
            tint(danger_text_rgb(colors), 150)
        } else {
            border_color(colors)
        };
        painter.rect_stroke(
            rect,
            egui::CornerRadius::same(12),
            egui::Stroke::new(1.0_f32, border),
            egui::StrokeKind::Inside,
        );

        let icon_c = egui::pos2(rect.left() + pad_x + 7.0, rect.center().y);
        if kind == ToastKind::Error {
            let d = danger_fill(colors);
            painter.circle_filled(icon_c, 8.0, d);
            let fg = egui::Color32::WHITE;
            painter.line_segment(
                [
                    egui::pos2(icon_c.x, icon_c.y - 4.0),
                    egui::pos2(icon_c.x, icon_c.y + 0.8),
                ],
                egui::Stroke::new(1.7_f32, fg),
            );
            painter.circle_filled(egui::pos2(icon_c.x, icon_c.y + 3.9), 1.05, fg);
        } else {
            painter.circle_filled(icon_c, 8.0, tint(colors.accent, if dark { 46 } else { 34 }));
            let fg = col(colors.accent);
            painter.add(egui::Shape::line(
                vec![
                    egui::pos2(icon_c.x - 3.4, icon_c.y + 0.2),
                    egui::pos2(icon_c.x - 0.9, icon_c.y + 2.7),
                    egui::pos2(icon_c.x + 3.8, icon_c.y - 2.6),
                ],
                egui::Stroke::new(1.7_f32, fg),
            ));
        }
        painter.galley(
            egui::pos2(rect.left() + pad_x + icon_w, rect.top() + pad_y),
            galley,
            text_color,
        );

        let remaining = (life - elapsed).max(0.02);
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f64(remaining));
    }

    fn handle_modals(
        &mut self,
        ui: &egui::Ui,
        library: &mut Library,
        colors: &ThemeColors,
        style: &egui::Style,
        outer: egui::Rect,
    ) {
        enum Which {
            RemoveBook(String, String),
            DeleteCategory(String),
        }
        enum Choice {
            Cancel,
            Confirm,
        }
        let which = if let Some((id, title)) = &self.confirm_remove_book {
            Some(Which::RemoveBook(id.clone(), title.clone()))
        } else if let Some(name) = &self.confirm_delete_category {
            Some(Which::DeleteCategory(name.clone()))
        } else {
            None
        };
        let Some(which) = which else {
            return;
        };

        let dark = colors.is_dark();
        let (title, body, confirm_label, confirm_hover): (String, String, &'static str, &'static str) = match &which {
            Which::RemoveBook(_, book_title) => (
                "Remove this book permanently?".to_string(),
                format!(
                    "“{book_title}” will be removed from your library, together with its reading progress, categories and cached cover.\n\nThe book file on your computer will NOT be deleted or changed."
                ),
                "Remove permanently",
                "Remove the library entry only",
            ),
            Which::DeleteCategory(name) => (
                format!("Delete the category “{name}”?"),
                "Books on this shelf will stay in your library and keep their files, progress and other categories. Only this category and its memberships are removed.".to_string(),
                "Delete category",
                "Books are kept",
            ),
        };

        // Dim everything behind the dialog; the scrim also swallows clicks so
        // the grid underneath cannot be activated while the dialog is open.
        ui.painter().rect_filled(
            outer,
            egui::CornerRadius::ZERO,
            egui::Color32::from_black_alpha(if dark { 150 } else { 92 }),
        );
        let scrim = ui.interact(
            outer,
            ui.id().with("ketab-lib-modal-scrim"),
            egui::Sense::click(),
        );
        let mut choice: Option<Choice> = if scrim.clicked() {
            Some(Choice::Cancel)
        } else {
            None
        };
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            choice = Some(Choice::Cancel);
        }
        let dialog_w = (outer.width().min(480.0) - 40.0).max(250.0);

        egui::Area::new(egui::Id::new("ketab-library-modal"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .movable(false)
            .interactable(true)
            .show(ui.ctx(), |ui| {
                ui.set_style(Arc::new(style.clone()));
                egui::Frame::NONE
                    .fill(col(colors.card))
                    .stroke(egui::Stroke::new(1.0_f32, border_color(colors)))
                    .corner_radius(egui::CornerRadius::same(14))
                    .inner_margin(egui::Margin::same(22))
                    .shadow(egui::Shadow {
                        offset: [0, 12],
                        blur: 36,
                        spread: 0,
                        color: egui::Color32::from_black_alpha(if dark { 130 } else { 70 }),
                    })
                    .show(ui, |ui| {
                        ui.set_width(dialog_w - 44.0);
                        ui.label(
                            egui::RichText::new(&title)
                                .size(18.0)
                                .color(col(colors.text)),
                        );
                        ui.add_space(9.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&body)
                                    .size(13.0)
                                    .color(col(colors.muted)),
                            )
                            .wrap(),
                        );
                        ui.add_space(18.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if ui
                                .add(danger_button(confirm_label, colors))
                                .on_hover_text(confirm_hover)
                                .clicked()
                            {
                                choice = Some(Choice::Confirm);
                            }
                            if ui.add(secondary_button("Cancel", colors)).clicked() {
                                choice = Some(Choice::Cancel);
                            }
                        });
                    });
            });

        match choice {
            None => {}
            Some(Choice::Cancel) => {
                self.confirm_remove_book = None;
                self.confirm_delete_category = None;
            }
            Some(Choice::Confirm) => match which {
                Which::RemoveBook(id, book_title) => {
                    self.confirm_remove_book = None;
                    if library.remove_permanently(&id) {
                        self.textures.remove(&id);
                        self.failed.remove(&id);
                        self.pending.remove(&id);
                        match library.save() {
                            Ok(()) => self.info(format!("Removed “{book_title}” from your library. The book file was not touched.")),
                            Err(e) => self.error(format!("Couldn’t save your library: {e}")),
                        }
                    }
                }
                Which::DeleteCategory(name) => {
                    self.confirm_delete_category = None;
                    if library.delete_category(&name) {
                        if let LibraryFilter::Category(selected) = &self.filter {
                            if selected.eq_ignore_ascii_case(&name) {
                                self.filter = LibraryFilter::All;
                            }
                        }
                        match library.save() {
                            Ok(()) => {
                                self.info(format!("Category “{name}” deleted. Books were kept."))
                            }
                            Err(e) => self.error(format!("Couldn’t save your library: {e}")),
                        }
                    }
                }
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Small state helpers
// ---------------------------------------------------------------------------

enum LibraryOp {
    ToggleFavorite {
        id: String,
        title: String,
    },
    /// Explicit right-click "Add to Read" / "Remove from Read" choice. It is
    /// the only UI operation that changes [`LibraryBook::read`].
    SetRead {
        id: String,
        title: String,
        read: bool,
    },
    SetCategory {
        id: String,
        title: String,
        category: String,
        on: bool,
    },
    SoftDelete {
        id: String,
        title: String,
    },
    Restore {
        id: String,
        title: String,
    },
    RequestRemove {
        id: String,
        title: String,
    },
}

/// Label of the right-click action that adds a book to, or removes it from,
/// the Read shelf. Adding is always an explicit user choice.
fn read_toggle_label(read: bool) -> &'static str {
    if read {
        "Remove from Read"
    } else {
        "Add to Read"
    }
}

/// Confirmation toast after the [`read_toggle_label`] action changed the flag.
fn read_toggle_message(title: &str, read: bool) -> String {
    if read {
        format!("Added “{title}” to Read.")
    } else {
        format!("Removed “{title}” from Read.")
    }
}

#[derive(Clone, Copy)]
enum ButtonStyle {
    Primary,
    Secondary,
    Subtle,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EmptyAction {
    AddBooks,
    Import,
    ClearSearch,
    ShowAll,
    ShowDeleted,
}

struct EmptyButton {
    label: &'static str,
    style: ButtonStyle,
    action: EmptyAction,
}

/// Sidebar counters computed in one pass over the catalogue.
struct SidebarCounts {
    all: usize,
    recent: usize,
    favorites: usize,
    read: usize,
    deleted: usize,
    categories: HashMap<String, usize>,
}

impl SidebarCounts {
    fn compute(library: &Library) -> Self {
        let mut counts = Self {
            all: 0,
            recent: 0,
            favorites: 0,
            read: 0,
            deleted: 0,
            categories: HashMap::new(),
        };
        for book in &library.data.books {
            if book.deleted {
                counts.deleted += 1;
                continue;
            }
            counts.all += 1;
            if book.last_read_at.is_some() {
                counts.recent += 1;
            }
            if book.favorite {
                counts.favorites += 1;
            }
            if book.read {
                counts.read += 1;
            }
            for category in &book.categories {
                *counts
                    .categories
                    .entry(category.to_lowercase())
                    .or_insert(0) += 1;
            }
        }
        counts
    }

    fn category(&self, name: &str) -> usize {
        self.categories
            .get(&name.to_lowercase())
            .copied()
            .unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------
// Theme helpers
// ---------------------------------------------------------------------------

fn col(rgb: [u8; 3]) -> egui::Color32 {
    ThemeColors::egui_color(rgb)
}

fn tint(rgb: [u8; 3], alpha: u8) -> egui::Color32 {
    ThemeColors::with_alpha(rgb, alpha)
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    crate::theme::mix_rgb(a, b, t)
}

/// Readable foreground (dark or white) on a solid background colour.
fn on_color(rgb: [u8; 3]) -> egui::Color32 {
    if crate::theme::luma(rgb) > 0.56 {
        egui::Color32::from_rgb(18, 20, 24)
    } else {
        egui::Color32::WHITE
    }
}

fn border_color(colors: &ThemeColors) -> egui::Color32 {
    col(mix(
        colors.card,
        colors.text,
        if colors.is_dark() { 0.17 } else { 0.14 },
    ))
}

fn success_rgb(colors: &ThemeColors) -> [u8; 3] {
    if colors.is_dark() {
        [112, 208, 156]
    } else {
        [22, 128, 86]
    }
}

/// Bright, readable error text on cards/bars.
fn danger_text_rgb(colors: &ThemeColors) -> [u8; 3] {
    if colors.is_dark() {
        [255, 146, 134]
    } else {
        [190, 48, 42]
    }
}

fn danger_text(colors: &ThemeColors) -> egui::Color32 {
    col(danger_text_rgb(colors))
}

/// Deep red used for solid danger fills (white text on top in every theme).
fn danger_fill(colors: &ThemeColors) -> egui::Color32 {
    let _ = colors;
    col([186, 52, 46])
}

/// Derive egui widget visuals from the active Ketab palette and install them
/// into `style` so the library screen looks consistent in all five themes.
fn apply_theme(style: &mut egui::Style, colors: &ThemeColors) {
    let dark = colors.is_dark();
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    let card_rgb = colors.card;
    let app_rgb = colors.app_bg;
    let field_rgb = mix(card_rgb, app_rgb, if dark { 0.30 } else { 0.42 });
    let button_rgb = mix(card_rgb, app_rgb, if dark { 0.34 } else { 0.50 });
    let hover_rgb = mix(card_rgb, colors.accent, if dark { 0.16 } else { 0.08 });
    let active_rgb = mix(card_rgb, colors.accent, if dark { 0.27 } else { 0.16 });
    let border = border_color(colors);
    let hover_border = col(mix(card_rgb, colors.accent, 0.55));

    v.dark_mode = dark;
    v.override_text_color = Some(col(colors.text));
    v.panel_fill = col(app_rgb);
    v.window_fill = col(card_rgb);
    v.window_stroke = egui::Stroke::new(1.0_f32, border);
    v.window_corner_radius = egui::CornerRadius::same(12);
    v.menu_corner_radius = egui::CornerRadius::same(9);
    v.window_shadow = egui::Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: egui::Color32::from_black_alpha(if dark { 120 } else { 36 }),
    };
    v.popup_shadow = egui::Shadow {
        offset: [0, 5],
        blur: 18,
        spread: 0,
        color: egui::Color32::from_black_alpha(if dark { 130 } else { 44 }),
    };
    v.extreme_bg_color = col(field_rgb);
    v.faint_bg_color = col(mix(card_rgb, app_rgb, 0.45));
    v.hyperlink_color = col(colors.accent);
    v.error_fg_color = danger_text(colors);
    v.warn_fg_color = col(colors.accent);
    v.selection.bg_fill = tint(colors.accent, if dark { 96 } else { 64 });
    v.selection.stroke = egui::Stroke::new(1.0_f32, col(colors.text));

    let radius = egui::CornerRadius::same(8);
    let make = |bg: egui::Color32, stroke: egui::Stroke, fg: egui::Color32, expansion: f32| {
        egui::style::WidgetVisuals {
            bg_fill: bg,
            weak_bg_fill: bg,
            bg_stroke: stroke,
            corner_radius: radius,
            fg_stroke: egui::Stroke::new(1.0_f32, fg),
            expansion,
        }
    };
    v.widgets.noninteractive = make(
        col(card_rgb),
        egui::Stroke::new(1.0_f32, border),
        col(colors.text),
        0.0,
    );
    v.widgets.inactive = make(
        col(button_rgb),
        egui::Stroke::new(1.0_f32, border),
        col(colors.text),
        0.0,
    );
    v.widgets.hovered = make(
        col(hover_rgb),
        egui::Stroke::new(1.0_f32, hover_border),
        col(colors.text),
        0.0,
    );
    v.widgets.active = make(
        col(active_rgb),
        egui::Stroke::new(1.0_f32, col(colors.accent)),
        col(colors.text),
        0.0,
    );
    v.widgets.open = make(
        col(active_rgb),
        egui::Stroke::new(1.0_f32, col(colors.accent)),
        col(colors.text),
        0.0,
    );
    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(11.0, 6.0);
    style.spacing.menu_margin = egui::Margin::same(6);
    // Keep widget text at the same sizes the host sets up, independent of the
    // style passed in (tests use egui's default style).
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(13.5));
    style
        .text_styles
        .insert(egui::TextStyle::Small, egui::FontId::proportional(11.5));
    style
        .text_styles
        .insert(egui::TextStyle::Heading, egui::FontId::proportional(22.0));
}

fn primary_button(label: &str, colors: &ThemeColors) -> egui::Button<'static> {
    let fg = on_color(colors.accent);
    egui::Button::new(egui::RichText::new(label).size(13.5).color(fg))
        .fill(col(colors.accent))
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(8))
        .min_size(egui::vec2(0.0, 32.0))
}

fn secondary_button(label: &str, colors: &ThemeColors) -> egui::Button<'static> {
    let fill = mix(colors.card, colors.app_bg, 0.32);
    egui::Button::new(
        egui::RichText::new(label)
            .size(13.5)
            .color(col(colors.text)),
    )
    .fill(col(fill))
    .stroke(egui::Stroke::new(1.0_f32, border_color(colors)))
    .corner_radius(egui::CornerRadius::same(8))
    .min_size(egui::vec2(0.0, 32.0))
}

fn danger_button(label: &str, colors: &ThemeColors) -> egui::Button<'static> {
    let fill = danger_fill(colors);
    egui::Button::new(
        egui::RichText::new(label)
            .size(13.5)
            .color(egui::Color32::WHITE),
    )
    .fill(fill)
    .stroke(egui::Stroke::NONE)
    .corner_radius(egui::CornerRadius::same(8))
    .min_size(egui::vec2(0.0, 32.0))
}

/// Muted text-link style button that warms up on hover (used for "Turn off
/// library").
fn link_button(ui: &mut egui::Ui, label: &str, colors: &ThemeColors) -> egui::Response {
    let font = egui::FontId::proportional(12.5);
    let probe = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), col(colors.muted));
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(probe.size().x + 16.0, 32.0),
        egui::Sense::click(),
    );
    let hovered = resp.hovered();
    let painter = ui.painter_at(rect);
    if hovered {
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(7),
            tint(colors.text, if colors.is_dark() { 22 } else { 12 }),
        );
    }
    let fg = if hovered {
        col(colors.text)
    } else {
        col(colors.muted)
    };
    let galley = painter.layout_no_wrap(label.to_string(), font, fg);
    painter.galley(
        egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn paint_brand_mark(painter: &egui::Painter, rect: egui::Rect, colors: &ThemeColors) {
    painter.rect_filled(rect, egui::CornerRadius::same(8), col(colors.accent));
    painter.add(
        egui::Shadow {
            offset: [0, 2],
            blur: 6,
            spread: 0,
            color: egui::Color32::from_black_alpha(if colors.is_dark() { 70 } else { 30 }),
        }
        .as_shape(rect, egui::CornerRadius::same(8)),
    );
    painter.rect_filled(rect, egui::CornerRadius::same(8), col(colors.accent));
    paint_icon(
        painter,
        NavIcon::Book,
        rect.center(),
        16.0,
        on_color(colors.accent),
    );
}

// ---------------------------------------------------------------------------
// Painted icons & text helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum NavIcon {
    All,
    Recent,
    Favorite,
    Read,
    Deleted,
    Folder,
    Book,
    Search,
    Check,
}

/// Small dependency-free vector icons so the UI never depends on emoji fonts.
fn paint_icon(painter: &egui::Painter, icon: NavIcon, c: egui::Pos2, s: f32, color: egui::Color32) {
    let sw = (s * 0.105).clamp(1.2, 2.2);
    let stroke = egui::Stroke::new(sw, color);
    let p = |dx: f32, dy: f32| c + egui::vec2(dx * s, dy * s);
    match icon {
        NavIcon::All => {
            let side = s * 0.34;
            let r = (s * 0.08).round().clamp(1.0, 2.0) as u8;
            for (dx, dy) in [
                (-0.26f32, -0.26f32),
                (0.26, -0.26),
                (-0.26, 0.26),
                (0.26, 0.26),
            ] {
                painter.rect_filled(
                    egui::Rect::from_center_size(p(dx, dy), egui::vec2(side, side)),
                    egui::CornerRadius::same(r),
                    color,
                );
            }
        }
        NavIcon::Recent => {
            painter.circle_stroke(c, s * 0.42, stroke);
            painter.line_segment([c, p(0.0, -0.23)], stroke);
            painter.line_segment([c, p(0.19, 0.11)], stroke);
        }
        NavIcon::Favorite => {
            let mut pts = Vec::with_capacity(10);
            for i in 0..10usize {
                let angle = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
                let r = if i % 2 == 0 { 0.49 } else { 0.22 };
                pts.push(p(angle.cos() * r, angle.sin() * r));
            }
            painter.add(egui::epaint::PathShape {
                points: pts,
                closed: true,
                fill: color,
                stroke: egui::epaint::PathStroke::NONE,
            });
        }
        NavIcon::Read => {
            painter.circle_stroke(c, s * 0.42, stroke);
            painter.add(egui::Shape::line(
                vec![p(-0.20, 0.01), p(-0.05, 0.16), p(0.22, -0.15)],
                stroke,
            ));
        }
        NavIcon::Deleted => {
            painter.line_segment([p(-0.44, -0.27), p(0.44, -0.27)], stroke);
            painter.add(egui::Shape::line(
                vec![
                    p(-0.17, -0.27),
                    p(-0.13, -0.41),
                    p(0.13, -0.41),
                    p(0.17, -0.27),
                ],
                stroke,
            ));
            painter.add(egui::Shape::line(
                vec![
                    p(-0.32, -0.13),
                    p(-0.27, 0.42),
                    p(0.27, 0.42),
                    p(0.32, -0.13),
                ],
                stroke,
            ));
            let thin = egui::Stroke::new(sw * 0.85, color);
            painter.line_segment([p(-0.10, 0.02), p(-0.08, 0.28)], thin);
            painter.line_segment([p(0.10, 0.02), p(0.08, 0.28)], thin);
        }
        NavIcon::Folder => {
            let body = egui::Rect::from_min_max(p(-0.5, -0.33), p(0.5, 0.42));
            let r = (s * 0.10).round().clamp(1.0, 3.0) as u8;
            painter.rect_filled(body, egui::CornerRadius::same(r), color);
            let tab = egui::Rect::from_min_max(p(-0.5, -0.44), p(-0.02, -0.14));
            painter.rect_filled(tab, egui::CornerRadius::same(r), color);
        }
        NavIcon::Book => {
            let outline = egui::Rect::from_min_max(p(-0.37, -0.48), p(0.37, 0.48));
            let r = (s * 0.09).round().clamp(1.0, 5.0) as u8;
            painter.rect_stroke(
                outline,
                egui::CornerRadius::same(r),
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.line_segment(
                [p(-0.20, -0.45), p(-0.20, 0.45)],
                egui::Stroke::new(sw * 0.8, color),
            );
            painter.line_segment(
                [p(-0.06, -0.14), p(0.20, -0.14)],
                egui::Stroke::new(sw * 0.8, color),
            );
            painter.line_segment(
                [p(-0.06, 0.03), p(0.20, 0.03)],
                egui::Stroke::new(sw * 0.8, color),
            );
        }
        NavIcon::Search => {
            painter.circle_stroke(p(-0.08, -0.08), s * 0.29, stroke);
            painter.line_segment(
                [p(0.14, 0.14), p(0.40, 0.40)],
                egui::Stroke::new(sw * 1.15, color),
            );
        }
        NavIcon::Check => {
            painter.add(egui::Shape::line(
                vec![p(-0.30, 0.02), p(-0.08, 0.24), p(0.32, -0.22)],
                egui::Stroke::new(sw * 1.2, color),
            ));
        }
    }
}

/// One-line text shortened with an ellipsis so it fits `max_w`.
fn ellipsize(painter: &egui::Painter, text: &str, font: egui::FontId, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    let full = painter.layout_no_wrap(text.to_string(), font.clone(), egui::Color32::WHITE);
    if full.size().x <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut probe: String = chars[..mid].iter().collect();
        probe.push('…');
        let w = painter
            .layout_no_wrap(probe, font.clone(), egui::Color32::WHITE)
            .size()
            .x;
        if w <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    out
}

/// Word-wrap `text` to `width`, clamping to `max_lines` with a trailing
/// ellipsis on the last line. Uses egui's own text layout so wrapping matches
/// the rest of the UI.
fn layout_clamped(
    ui: &egui::Ui,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
    width: f32,
    max_lines: usize,
) -> Arc<egui::Galley> {
    let full = ui
        .painter()
        .layout(text.to_string(), font.clone(), color, width);
    if full.rows.len() <= max_lines {
        return full;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut probe: String = chars[..mid].iter().collect();
        probe.push('…');
        let g = ui.painter().layout(probe, font.clone(), color, width);
        if g.rows.len() <= max_lines {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    ui.painter().layout(out, font, color, width)
}

/// Small rounded status pill with optional leading icon. Returns the x
/// coordinate where the next chip should start (unchanged if it did not fit).
fn draw_chip(
    painter: &egui::Painter,
    x: f32,
    y: f32,
    right: f32,
    label: &str,
    fg: egui::Color32,
    bg: egui::Color32,
    icon: Option<NavIcon>,
) -> f32 {
    let font = egui::FontId::proportional(CHIP_SIZE);
    let galley = painter.layout_no_wrap(label.to_string(), font, fg);
    let icon_w = if icon.is_some() { 12.0 } else { 0.0 };
    let pad = 7.0;
    let w = pad * 2.0 + icon_w + galley.size().x;
    if x + w > right {
        return x;
    }
    let rect = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, CHIP_H));
    painter.rect_filled(rect, egui::CornerRadius::same(6), bg);
    let mut tx = rect.left() + pad;
    if let Some(ic) = icon {
        paint_icon(painter, ic, egui::pos2(tx + 5.0, rect.center().y), 10.5, fg);
        tx += icon_w;
    }
    painter.galley(
        egui::pos2(tx, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );
    rect.right() + 5.0
}

// ---------------------------------------------------------------------------
// Painted sidebar rows
// ---------------------------------------------------------------------------

fn nav_row(
    ui: &mut egui::Ui,
    colors: &ThemeColors,
    icon: NavIcon,
    label: &str,
    count: usize,
    selected: bool,
) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), egui::Sense::click());
    let dark = colors.is_dark();
    let accent = col(colors.accent);
    let hovered = resp.hovered();
    let painter = ui.painter_at(rect);
    if selected {
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(8),
            tint(colors.accent, if dark { 44 } else { 28 }),
        );
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 3.0, rect.center().y - 8.0),
            egui::vec2(3.0, 16.0),
        );
        painter.rect_filled(bar, egui::CornerRadius::same(2), accent);
    } else if hovered {
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(8),
            tint(colors.text, if dark { 22 } else { 13 }),
        );
    }
    let fg = if selected { accent } else { col(colors.text) };
    paint_icon(
        &painter,
        icon,
        egui::pos2(rect.left() + 19.0, rect.center().y),
        14.0,
        if selected { accent } else { col(colors.muted) },
    );

    let count_color = if selected { accent } else { col(colors.muted) };
    let count_galley = painter.layout_no_wrap(
        count.to_string(),
        egui::FontId::proportional(12.0),
        count_color,
    );
    let count_w = count_galley.size().x;
    let count_pos = egui::pos2(
        rect.right() - 12.0 - count_w,
        rect.center().y - count_galley.size().y * 0.5,
    );
    painter.galley(count_pos, count_galley, count_color);

    let label_x = rect.left() + 35.0;
    let max_w = (rect.right() - 12.0 - count_w - 8.0 - label_x).max(16.0);
    let font = egui::FontId::proportional(14.0);
    let text = ellipsize(&painter, label, font.clone(), max_w);
    painter.text(
        egui::pos2(label_x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        font,
        fg,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn categories_header(ui: &mut egui::Ui, colors: &ThemeColors, expanded: bool) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 27.0), egui::Sense::click());
    let hovered = resp.hovered();
    let painter = ui.painter_at(rect);
    if hovered {
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(6),
            tint(colors.text, if colors.is_dark() { 20 } else { 12 }),
        );
    }
    let cx = rect.left() + 13.0;
    let cy = rect.center().y;
    let pts = if expanded {
        vec![
            egui::pos2(cx - 4.0, cy - 2.0),
            egui::pos2(cx + 4.0, cy - 2.0),
            egui::pos2(cx, cy + 3.5),
        ]
    } else {
        vec![
            egui::pos2(cx - 2.0, cy - 4.0),
            egui::pos2(cx + 3.5, cy),
            egui::pos2(cx - 2.0, cy + 4.0),
        ]
    };
    painter.add(egui::Shape::convex_polygon(
        pts,
        col(colors.muted),
        egui::Stroke::NONE,
    ));
    painter.text(
        egui::pos2(rect.left() + 25.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        "CATEGORIES",
        egui::FontId::proportional(10.5),
        col(colors.muted),
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Category row. Returns `(row_clicked, delete_clicked)`; the small × button is
/// a nested hit target that never selects the row.
fn category_row(
    ui: &mut egui::Ui,
    colors: &ThemeColors,
    name: &str,
    count: usize,
    selected: bool,
) -> (bool, bool) {
    let dark = colors.is_dark();
    let accent = col(colors.accent);
    let muted = col(colors.muted);
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::click());
    let del_rect = egui::Rect::from_center_size(
        egui::pos2(rect.right() - 16.0, rect.center().y),
        egui::vec2(24.0, 24.0),
    );
    let del_resp = ui.interact(
        del_rect,
        ui.id().with(("ketab-lib-del-category", name)),
        egui::Sense::click(),
    );
    let del_clicked = del_resp.clicked();
    let del_hovered = del_resp.hovered();
    let row_hovered = resp.hovered();
    let painter = ui.painter_at(rect);
    if selected {
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(8),
            tint(colors.accent, if dark { 44 } else { 28 }),
        );
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 3.0, rect.center().y - 8.0),
            egui::vec2(3.0, 16.0),
        );
        painter.rect_filled(bar, egui::CornerRadius::same(2), accent);
    } else if row_hovered || del_hovered {
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(8),
            tint(colors.text, if dark { 20 } else { 12 }),
        );
    }
    let fg = if selected { accent } else { col(colors.text) };
    paint_icon(
        &painter,
        NavIcon::Folder,
        egui::pos2(rect.left() + 19.0, rect.center().y),
        13.0,
        if selected { accent } else { muted },
    );

    let count_right = del_rect.left() - 3.0;
    let count_color = if selected { accent } else { muted };
    let count_galley = painter.layout_no_wrap(
        count.to_string(),
        egui::FontId::proportional(11.5),
        count_color,
    );
    let count_w = count_galley.size().x;
    painter.galley(
        egui::pos2(
            count_right - count_w,
            rect.center().y - count_galley.size().y * 0.5,
        ),
        count_galley,
        count_color,
    );

    let label_x = rect.left() + 35.0;
    let max_w = (count_right - count_w - 8.0 - label_x).max(14.0);
    let font = egui::FontId::proportional(13.5);
    let text = ellipsize(&painter, name, font.clone(), max_w);
    painter.text(
        egui::pos2(label_x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        font,
        fg,
    );

    // Delete "×" affordance: subtle when idle, clearly red on hover.
    if del_hovered {
        painter.rect_filled(
            del_rect,
            egui::CornerRadius::same(6),
            tint(colors.text, if dark { 28 } else { 16 }),
        );
    }
    let x_color = if del_hovered {
        danger_text(colors)
    } else {
        tint(colors.muted, if selected { 200 } else { 120 })
    };
    let xc = del_rect.center();
    let r = 3.5;
    let xs = egui::Stroke::new(1.5_f32, x_color);
    painter.line_segment(
        [
            egui::pos2(xc.x - r, xc.y - r),
            egui::pos2(xc.x + r, xc.y + r),
        ],
        xs,
    );
    painter.line_segment(
        [
            egui::pos2(xc.x + r, xc.y - r),
            egui::pos2(xc.x - r, xc.y + r),
        ],
        xs,
    );

    if del_hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        let _ = del_resp.on_hover_text("Delete category (books are kept)");
    } else if row_hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    (resp.clicked() && !del_clicked, del_clicked)
}

// ---------------------------------------------------------------------------
// Empty states
// ---------------------------------------------------------------------------

fn draw_empty(
    ui: &mut egui::Ui,
    colors: &ThemeColors,
    icon: NavIcon,
    title: &str,
    body: &str,
    buttons: &[EmptyButton],
) -> Option<EmptyAction> {
    let dark = colors.is_dark();
    let avail_h = ui.available_height().max(80.0);
    // On short windows (minimum height) the header can take most of the
    // column; shrink the illustration and spacing so prompts and buttons fit.
    let compact = avail_h < 300.0;
    let top = if compact {
        4.0
    } else {
        (avail_h * 0.12).clamp(14.0, 78.0)
    };
    let icon_box = if compact { 48.0 } else { 76.0 };
    let icon_radius = icon_box * 0.5 - 2.0;
    let icon_size = if compact { 19.0 } else { 27.0 };
    let title_size = if compact { 17.0 } else { 19.0 };
    let body_size = if compact { 12.5 } else { 13.0 };
    let button_height = if compact { 30.0 } else { 34.0 };
    ui.add_space(top);
    let mut clicked: Option<EmptyAction> = None;
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing = if compact {
            egui::vec2(6.0, 4.0)
        } else {
            egui::vec2(8.0, 6.0)
        };
        let (icon_rect, _) =
            ui.allocate_exact_size(egui::vec2(icon_box, icon_box), egui::Sense::hover());
        let c = icon_rect.center();
        let p = ui.painter();
        p.circle_filled(
            c,
            icon_radius,
            tint(colors.accent, if dark { 38 } else { 20 }),
        );
        p.circle_stroke(
            c,
            icon_radius,
            egui::Stroke::new(1.0_f32, tint(colors.accent, if dark { 74 } else { 46 })),
        );
        paint_icon(p, icon, c, icon_size, col(colors.accent));
        ui.add_space(if compact { 4.0 } else { 9.0 });
        ui.add(
            egui::Label::new(
                egui::RichText::new(title)
                    .size(title_size)
                    .color(col(colors.text)),
            )
            .wrap(),
        );
        ui.add_space(if compact { 0.0 } else { 1.0 });
        ui.add(
            egui::Label::new(
                egui::RichText::new(body)
                    .size(body_size)
                    .color(col(colors.muted)),
            )
            .wrap(),
        );
        if !buttons.is_empty() {
            ui.add_space(if compact { 6.0 } else { 11.0 });
        }
        for button in buttons {
            let resp = match button.style {
                ButtonStyle::Primary => ui.add(
                    primary_button(button.label, colors).min_size(egui::vec2(156.0, button_height)),
                ),
                ButtonStyle::Secondary => ui.add(
                    secondary_button(button.label, colors)
                        .min_size(egui::vec2(156.0, button_height)),
                ),
                ButtonStyle::Subtle => ui.add(
                    egui::Button::new(
                        egui::RichText::new(button.label)
                            .size(12.5)
                            .color(col(colors.accent)),
                    )
                    .frame(false)
                    .corner_radius(egui::CornerRadius::same(7)),
                ),
            };
            if resp.clicked() {
                clicked = Some(button.action);
            }
        }
    });
    clicked
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemePreset;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = COUNTER.fetch_add(1, AtomicOrdering::SeqCst);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "ketab-library-ui-test-{tag}-{}-{n}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn raw_input(time: f64, w: f32, h: f32) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(w, h),
            )),
            time: Some(time),
            ..Default::default()
        }
    }

    /// Run one headless frame of the library UI inside a central panel.
    fn frame(
        ctx: &egui::Context,
        state: &mut LibraryUi,
        library: &mut Library,
        colors: &ThemeColors,
        can_return: bool,
        time: f64,
        size: (f32, f32),
    ) -> Vec<LibraryAction> {
        let mut actions = Vec::new();
        let _ = ctx.run(raw_input(time, size.0, size.1), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                actions = state.show(ui, library, colors, can_return);
            });
        });
        actions
    }

    /// One headless frame with real pointer events, returning both the emitted
    /// host actions and the painted output so tests can locate real controls.
    #[allow(clippy::too_many_arguments)]
    fn frame_input(
        ctx: &egui::Context,
        state: &mut LibraryUi,
        library: &mut Library,
        colors: &ThemeColors,
        can_return: bool,
        time: f64,
        size: (f32, f32),
        events: Vec<egui::Event>,
    ) -> (Vec<LibraryAction>, egui::FullOutput) {
        let mut actions = Vec::new();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size.0, size.1),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        let output = ctx.run(raw, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                actions = state.show(ui, library, colors, can_return);
            });
        });
        (actions, output)
    }

    fn collect_text_centers(shape: &egui::Shape, wanted: &str, out: &mut Vec<egui::Pos2>) {
        match shape {
            egui::Shape::Text(text) => {
                if text.galley.text() == wanted {
                    out.push(egui::Rect::from_min_size(text.pos, text.galley.size()).center());
                }
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect_text_centers(shape, wanted, out);
                }
            }
            _ => {}
        }
    }

    fn text_centers(output: &egui::FullOutput, wanted: &str) -> Vec<egui::Pos2> {
        let mut out = Vec::new();
        for clipped in &output.shapes {
            collect_text_centers(&clipped.shape, wanted, &mut out);
        }
        out
    }

    /// Click at `pos` through the same pointer events a real mouse produces.
    #[allow(clippy::too_many_arguments)]
    fn click_at(
        ctx: &egui::Context,
        state: &mut LibraryUi,
        library: &mut Library,
        colors: &ThemeColors,
        can_return: bool,
        mut time: f64,
        size: (f32, f32),
        pos: egui::Pos2,
    ) -> (Vec<LibraryAction>, f64) {
        let press = |pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        let mut actions = Vec::new();
        for events in [
            vec![egui::Event::PointerMoved(pos)],
            vec![press(true)],
            vec![press(false)],
            vec![],
        ] {
            time += 0.05;
            let (frame_actions, _) =
                frame_input(ctx, state, library, colors, can_return, time, size, events);
            actions.extend(frame_actions);
        }
        (actions, time)
    }

    fn book(id: &str, title: &str, author: &str, path: PathBuf) -> LibraryBook {
        LibraryBook {
            id: id.into(),
            path,
            title: title.into(),
            author: author.into(),
            kind: "EPUB".into(),
            added_at: 100,
            ..Default::default()
        }
    }

    #[test]
    fn empty_library_renders_in_every_theme_without_touching_disk() {
        let dir = TempDir::new("empty");
        let colors_list = [
            ThemeColors::preset(ThemePreset::Day),
            ThemeColors::preset(ThemePreset::Night),
            ThemeColors::preset(ThemePreset::LightSepia),
            ThemeColors::preset(ThemePreset::DarkSepia),
        ];
        let mut state = LibraryUi::new();
        let mut library = Library::load_from(&dir.path);
        for colors in &colors_list {
            let ctx = egui::Context::default();
            let actions = frame(
                &ctx,
                &mut state,
                &mut library,
                colors,
                false,
                0.0,
                (560.0, 420.0),
            );
            assert!(actions.is_empty());
            let actions = frame(
                &ctx,
                &mut state,
                &mut library,
                colors,
                true,
                0.033,
                (1150.0, 880.0),
            );
            assert!(actions.is_empty());
        }
        // The constructor and empty screen do no filesystem work at all: no
        // library file, no covers folder, no worker thread.
        assert!(state.session_dir.as_ref() == Some(&library.data_dir));
        assert!(state.textures.is_empty());
        assert!(state.pending.is_empty());
        assert!(
            state.job_tx.is_none(),
            "no cover worker is spawned for an empty library"
        );
        assert!(!dir.path.join("library.json").exists());
        assert!(!dir.path.join("covers").exists());
    }

    #[test]
    fn populated_library_renders_narrow_and_wide_in_all_themes() {
        let dir = TempDir::new("populated");
        let mut library = Library::load_from(&dir.path);
        library.data.categories = vec![
            "Sci-Fi".into(),
            "A very long category name that must be ellipsized nicely".into(),
        ];
        // Mix of existing (dummy, invalid for covers) files and missing files.
        for i in 0..23 {
            let id = format!("book{i:02}");
            let path = if i % 4 == 3 {
                dir.path.join(format!("missing-{i}.epub"))
            } else {
                dir.path.join(format!("present-{i}.epub"))
            };
            if i % 4 != 3 {
                std::fs::write(
                    &path,
                    b"not really an epub, so the cover worker reports an error",
                )
                .unwrap();
            }
            let mut b = book(
                &id,
                &format!("A Rather Long Book Title Number {i} That Wraps And Must Be Clamped"),
                if i % 3 == 0 { "" } else { "Some Author" },
                path,
            );
            b.favorite = i % 5 == 0;
            b.read = i % 7 == 0;
            if i % 6 == 1 {
                b.last_read_at = Some(1000 + i as u64);
                b.progress_page = 3;
                b.progress_total = 10;
            }
            if i % 2 == 0 {
                b.categories.push("Sci-Fi".into());
            }
            if i == 1 {
                b.deleted = true;
            }
            library.data.books.push(b);
        }
        create_dummy_cover(&library, "book00");
        library.save().unwrap();

        let mut state = LibraryUi::new();
        let mut time = 0.0;
        // One egui context for the whole test, exactly like the real app:
        // texture handles loaded in earlier frames stay valid across themes.
        let ctx = egui::Context::default();
        for colors in [
            ThemeColors::preset(ThemePreset::Day),
            ThemeColors::preset(ThemePreset::Night),
            ThemeColors::preset(ThemePreset::LightSepia),
            ThemeColors::preset(ThemePreset::DarkSepia),
        ] {
            for size in [(560.0, 420.0), (800.0, 600.0), (1500.0, 900.0)] {
                for _ in 0..4 {
                    time += 0.05;
                    let actions = frame(&ctx, &mut state, &mut library, &colors, true, time, size);
                    assert!(
                        actions.is_empty(),
                        "rendering should not emit actions on its own"
                    );
                }
            }
        }
        // "book00" had a cached PNG: the worker should have loaded it.
        let mut loaded = false;
        for _ in 0..200 {
            time += 0.05;
            let _ = frame(
                &ctx,
                &mut state,
                &mut library,
                &ThemeColors::preset(ThemePreset::Day),
                true,
                time,
                (1150.0, 880.0),
            );
            if state.textures.contains_key("book00") && !state.pending.contains("book00") {
                loaded = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            loaded,
            "cached cover for a visible book should arrive through the worker"
        );
        // Dummy files fail to open: they become failed placeholders, not retry loops.
        for _ in 0..400 {
            if state.pending.is_empty() {
                break;
            }
            time += 0.05;
            let _ = frame(
                &ctx,
                &mut state,
                &mut library,
                &ThemeColors::preset(ThemePreset::Day),
                true,
                time,
                (1150.0, 880.0),
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            state.pending.is_empty(),
            "worker should settle all visible cover requests"
        );
        // book02 is a present-but-invalid dummy file in the default view; it
        // must be remembered as failed so the worker is not asked again.
        assert!(
            state.failed.contains("book02"),
            "invalid dummy book should be remembered as failed"
        );
        assert!(!state.failed.contains("book00"));
        assert!(!state.textures.contains_key("book02"));
        // Filtering to Deleted and rendering should not panic either.
        state.filter = LibraryFilter::Deleted;
        let _ = frame(
            &ctx,
            &mut state,
            &mut library,
            &ThemeColors::preset(ThemePreset::Night),
            false,
            time + 1.0,
            (560.0, 420.0),
        );
        assert_eq!(state.filter, LibraryFilter::Deleted);
        // Search with no results renders the empty state.
        state.filter = LibraryFilter::All;
        state.search = "zzzz-no-such-title".into();
        let _ = frame(
            &ctx,
            &mut state,
            &mut library,
            &ThemeColors::preset(ThemePreset::LightSepia),
            false,
            time + 2.0,
            (560.0, 420.0),
        );
        // All remaining views render with data or their empty state.
        for filter in [
            LibraryFilter::RecentlyRead,
            LibraryFilter::Favorites,
            LibraryFilter::Read,
            LibraryFilter::Category("Sci-Fi".into()),
            LibraryFilter::Category("Nope".into()),
            LibraryFilter::Category(
                "A very long category name that must be ellipsized nicely".into(),
            ),
        ] {
            state.filter = filter;
            state.search.clear();
            let _ = frame(
                &ctx,
                &mut state,
                &mut library,
                &ThemeColors::preset(ThemePreset::Day),
                true,
                time + 3.0,
                (560.0, 420.0),
            );
        }
        // No stray covers folder was created outside the library's data dir.
        assert!(dir.path.join("library.json").is_file());
    }

    fn create_dummy_cover(library: &Library, id: &str) {
        let mut img = image::RgbaImage::new(COVER_W, COVER_H);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgba([
                (x % 256) as u8,
                (y % 256) as u8,
                180,
                if x < 6 { 0 } else { 255 },
            ]);
        }
        library.save_cover_png(id, &img).unwrap();
    }

    #[test]
    fn worker_reads_cache_first_and_reports_missing_or_invalid_files() {
        let dir = TempDir::new("worker");
        // Cache hit wins even when the book file does not exist.
        let cached = image::RgbaImage::from_pixel(12, 18, image::Rgba([250, 120, 30, 255]));
        library::save_cover_png_to(&dir.path, "cached-id", &cached).unwrap();
        let job = CoverJob {
            id: "cached-id".into(),
            path: dir.path.join("gone.epub"),
            data_dir: dir.path.clone(),
        };
        let img = produce_cover(&job).expect("cache hit");
        assert_eq!(img.size, [12, 18]);
        assert_eq!(img.pixels[0], egui::Color32::from_rgb(250, 120, 30));

        // Missing file without a cache entry: clear error, no cache file.
        let job = CoverJob {
            id: "missing-id".into(),
            path: dir.path.join("gone.epub"),
            data_dir: dir.path.clone(),
        };
        let err = produce_cover(&job).unwrap_err();
        assert!(err.to_lowercase().contains("missing"), "{err}");
        assert!(!library::cover_cache_path_in(&dir.path, "missing-id").exists());

        // Invalid book file: error from Document::open, still no cache file.
        let bogus = dir.path.join("bogus.epub");
        std::fs::write(&bogus, b"this is not an epub").unwrap();
        let job = CoverJob {
            id: "bogus-id".into(),
            path: bogus,
            data_dir: dir.path.clone(),
        };
        assert!(produce_cover(&job).is_err());
        assert!(!library::cover_cache_path_in(&dir.path, "bogus-id").exists());
    }

    #[test]
    fn worker_generates_and_caches_cover_from_real_epub() {
        let dir = TempDir::new("worker-epub");
        let epub = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.epub");
        let job = CoverJob {
            id: "dune-epub-id".into(),
            path: epub,
            data_dir: dir.path.clone(),
        };
        let img = produce_cover(&job).expect("the fixture EPUB has a cover image");
        assert_eq!(img.size, [COVER_W as usize, COVER_H as usize]);
        // Cache file was written and can be read back as straight RGBA PNG.
        let saved = library::load_cover_png_from(&dir.path, "dune-epub-id").expect("cover cached");
        assert_eq!(saved.dimensions(), (COVER_W, COVER_H));
        // A second run takes the cache path and returns the same image.
        let img2 = produce_cover(&job).expect("cached cover");
        assert_eq!(img2.size, img.size);
        assert_eq!(img2.pixels, img.pixels);
        // At least some pixels are opaque and non-transparent bars exist if the
        // cover is narrower than 3:4; in all cases the centre column is painted.
        let center = img.pixels[(COVER_H as usize / 2) * COVER_W as usize + COVER_W as usize / 2];
        assert_ne!(center.a(), 0, "cover centre should be opaque artwork");
    }

    #[test]
    fn texture_cache_evicts_least_recently_used_non_visible_only() {
        let ctx = egui::Context::default();
        let mut state = LibraryUi::new();
        let tiny = egui::ColorImage::new([1, 1], egui::Color32::WHITE);
        for i in 0..(MAX_TEXTURES + 12) {
            let handle = ctx.load_texture(
                format!("ketab-test-cover-{i}"),
                tiny.clone(),
                egui::TextureOptions::LINEAR,
            );
            state.textures.insert(
                format!("id-{i}"),
                CachedTexture {
                    handle,
                    last_used: i as u64,
                },
            );
        }
        state.frame = 1000;
        // Newest visible texture is protected even though its tick is old.
        state.visible_ids.insert("id-0".to_string());
        state
            .visible_ids
            .insert(format!("id-{}", MAX_TEXTURES + 11));
        state.evict_textures();
        assert_eq!(state.textures.len(), MAX_TEXTURES);
        assert!(
            state.textures.contains_key("id-0"),
            "visible texture must never be evicted"
        );
        assert!(
            !state.textures.contains_key("id-1"),
            "least recently used non-visible texture goes first"
        );
        assert!(state
            .textures
            .contains_key(&format!("id-{}", MAX_TEXTURES + 11)));
        assert!(state
            .textures
            .contains_key(&format!("id-{}", MAX_TEXTURES + 2)));
        // Simulating a frame where one of the old textures is visible protects it.
        state.visible_ids.clear();
        state
            .visible_ids
            .insert(format!("id-{}", MAX_TEXTURES + 10));
        state
            .textures
            .get_mut(&format!("id-{}", MAX_TEXTURES + 5))
            .unwrap()
            .last_used = 2000;
        state.visible_ids.insert(format!("id-{}", MAX_TEXTURES + 5));
        state.evict_textures();
        assert!(state
            .textures
            .contains_key(&format!("id-{}", MAX_TEXTURES + 5)));
        assert!(state
            .textures
            .contains_key(&format!("id-{}", MAX_TEXTURES + 10)));
        assert_eq!(state.textures.len(), MAX_TEXTURES);
    }

    #[test]
    fn external_status_and_error_toasts_expire() {
        let dir = TempDir::new("toast");
        let colors = ThemeColors::preset(ThemePreset::Day);
        let mut state = LibraryUi::new();
        let mut library = Library::load_from(&dir.path);
        let ctx = egui::Context::default();

        state.set_status("Added 2 books");
        let _ = frame(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            10.0,
            (900.0, 650.0),
        );
        let toast = state.toast.as_ref().expect("status toast visible");
        assert!(toast.kind == ToastKind::Info);
        assert_eq!(toast.shown_at, 10.0);
        assert_eq!(toast.text, "Added 2 books");
        // Still visible inside its lifetime.
        let _ = frame(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            10.0 + TOAST_SECS * 0.5,
            (900.0, 650.0),
        );
        assert!(state.toast.is_some());
        // Cleared once expired.
        let _ = frame(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            10.0 + TOAST_SECS + 0.2,
            (900.0, 650.0),
        );
        assert!(state.toast.is_none());

        state.set_error("Could not import that file");
        let _ = frame(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            20.0,
            (900.0, 650.0),
        );
        assert!(state.toast.as_ref().unwrap().kind == ToastKind::Error);
        let _ = frame(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            20.0 + ERROR_TOAST_SECS + 0.2,
            (900.0, 650.0),
        );
        assert!(state.toast.is_none());

        // Empty messages clear the toast instead of showing an empty pill.
        state.set_status("  ");
        assert!(state.toast.is_none());
        state.set_status("ok");
        state.set_error("");
        assert!(state.toast.is_none());
    }

    #[test]
    fn sidebar_counts_match_library_count_for() {
        let dir = TempDir::new("counts");
        let library = Library::from_test_data(&dir.path);
        let counts = SidebarCounts::compute(&library);
        assert_eq!(counts.all, library.count_for(&LibraryFilter::All));
        assert_eq!(
            counts.recent,
            library.count_for(&LibraryFilter::RecentlyRead)
        );
        assert_eq!(
            counts.favorites,
            library.count_for(&LibraryFilter::Favorites)
        );
        assert_eq!(counts.read, library.count_for(&LibraryFilter::Read));
        assert_eq!(counts.deleted, library.count_for(&LibraryFilter::Deleted));
        for category in &library.data.categories {
            assert_eq!(
                counts.category(category),
                library.count_for(&LibraryFilter::Category(category.clone())),
                "{category}"
            );
            assert_eq!(
                counts.category(&category.to_lowercase()),
                library.count_for(&LibraryFilter::Category(category.clone()))
            );
        }
        assert_eq!(counts.category("does not exist"), 0);
    }

    #[test]
    fn text_helpers_ellipsize_and_clamp_with_infinite_fonts() {
        // Painting helpers need a live egui context for fonts/textures.
        let ctx = egui::Context::default();
        let _ = ctx.run(raw_input(0.0, 800.0, 600.0), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let painter = ui.painter();
                let font = egui::FontId::proportional(13.5);
                let short = ellipsize(painter, "Short", font.clone(), 300.0);
                assert_eq!(short, "Short");
                let long = ellipsize(painter, "A title that is far too long to fit inside a narrow book card", font.clone(), 110.0);
                assert!(long.ends_with('…'), "{long}");
                let full_w = painter.layout_no_wrap("A title that is far too long to fit inside a narrow book card".into(), font.clone(), egui::Color32::WHITE).size().x;
                assert!(full_w > 110.0);
                assert!(painter.layout_no_wrap(long.clone(), font.clone(), egui::Color32::WHITE).size().x <= 110.5);
                assert_eq!(ellipsize(painter, "Anything", font.clone(), 0.0), "");

                let color = egui::Color32::WHITE;
                let one_line = layout_clamped(ui, "Tiny", font.clone(), color, 150.0, 2);
                assert!(one_line.rows.len() <= 2);
                let many = layout_clamped(ui, "A very long title with lots of words that keeps wrapping onto many lines and cannot possibly fit into two lines of text", font.clone(), color, 150.0, 2);
                assert!(many.rows.len() <= 2, "clamped to two lines, got {}", many.rows.len());
                // A single long unbroken word is also clamped by characters.
                let unbroken = layout_clamped(ui, &"W".repeat(120), font, color, 120.0, 2);
                assert!(unbroken.rows.len() <= 2);
            });
        });
    }

    #[test]
    fn read_toggle_labels_and_empty_copy_point_at_the_explicit_right_click_action() {
        // Not yet in Read: the context-menu action clearly offers "Add to Read".
        assert_eq!(read_toggle_label(false), "Add to Read");
        // Already in Read: the same slot offers "Remove from Read".
        assert_eq!(read_toggle_label(true), "Remove from Read");
        // Confirmation toasts after the explicit choice changed the flag.
        assert_eq!(read_toggle_message("Dune", true), "Added “Dune” to Read.");
        assert_eq!(
            read_toggle_message("Dune", false),
            "Removed “Dune” from Read."
        );
        // The Read empty state teaches the right-click flow instead of
        // promising that finished books are collected automatically.
        assert!(
            READ_EMPTY_BODY.contains("Right-click"),
            "{}",
            READ_EMPTY_BODY
        );
        assert!(
            READ_EMPTY_BODY.contains("Add to Read"),
            "{}",
            READ_EMPTY_BODY
        );
        let copy = format!("{READ_EMPTY_TITLE}\n{READ_EMPTY_BODY}").to_lowercase();
        for stale in ["finish", "mark as read", "mark as unread", "automatically"] {
            assert!(
                !copy.contains(stale),
                "stale Read copy mentions “{stale}”: {copy}"
            );
        }
    }

    #[test]
    fn only_the_explicit_set_read_action_toggles_read_saves_and_keeps_progress() {
        let dir = TempDir::new("read-op");
        let colors = ThemeColors::preset(ThemePreset::Day);
        let mut state = LibraryUi::new();
        let mut library = Library::load_from(&dir.path);
        library.data.categories = vec!["Sci-Fi".into()];
        // A missing file keeps the cover worker idle; the card and menu still
        // exist for the record.
        let mut b = book(
            "a",
            "Dune",
            "Frank Herbert",
            dir.path.join("not-on-disk.epub"),
        );
        b.last_read_at = Some(500);
        b.progress_page = 3;
        b.progress_total = 10;
        library.data.books.push(b);
        library.save().unwrap();
        assert!(!library.find("a").unwrap().read);

        // Reading to the very end through the backend records progress only.
        assert!(library.mark_opened("a", 99, 100));
        library.save().unwrap();
        assert!(
            !library.find("a").unwrap().read,
            "reading to the end never adds a book to Read"
        );

        // Rendering the grid in every relevant view never toggles read and
        // never opens a book by itself.
        let ctx = egui::Context::default();
        for filter in [
            LibraryFilter::All,
            LibraryFilter::RecentlyRead,
            LibraryFilter::Read,
            LibraryFilter::Favorites,
            LibraryFilter::Deleted,
        ] {
            state.filter = filter;
            let actions = frame(
                &ctx,
                &mut state,
                &mut library,
                &colors,
                true,
                0.0,
                (900.0, 650.0),
            );
            assert!(
                actions.is_empty(),
                "rendering emits no open action on its own"
            );
            assert!(
                !library.find("a").unwrap().read,
                "rendering must not toggle read"
            );
        }
        // No single-click, double-click or keyboard shortcut toggles read:
        // turning to the final page (page index 99 of 100) through the reading
        // backend still leaves the flag untouched.
        assert!(library.mark_opened("a", 99, 100));
        library.save().unwrap();
        assert!(!library.find("a").unwrap().read);
        state.filter = LibraryFilter::All;

        // None of the other context-menu operations touches the read flag.
        state.apply_ops(
            &mut library,
            vec![
                LibraryOp::ToggleFavorite {
                    id: "a".into(),
                    title: "Dune".into(),
                },
                LibraryOp::SetCategory {
                    id: "a".into(),
                    title: "Dune".into(),
                    category: "Sci-Fi".into(),
                    on: true,
                },
                LibraryOp::SoftDelete {
                    id: "a".into(),
                    title: "Dune".into(),
                },
                LibraryOp::Restore {
                    id: "a".into(),
                    title: "Dune".into(),
                },
                LibraryOp::RequestRemove {
                    id: "a".into(),
                    title: "Dune".into(),
                },
            ],
        );
        assert!(
            !library.find("a").unwrap().read,
            "only the Add to Read action may set read"
        );
        assert!(library.find("a").unwrap().favorite);
        assert!(!library.find("a").unwrap().deleted);
        assert_eq!(
            library.find("a").unwrap().categories,
            vec!["Sci-Fi".to_string()]
        );
        assert!(
            state.confirm_remove_book.is_some(),
            "remove still asks for confirmation"
        );
        state.confirm_remove_book = None;

        // Right-click → "Add to Read": sets the flag, saves immediately, confirms.
        state.apply_ops(
            &mut library,
            vec![LibraryOp::SetRead {
                id: "a".into(),
                title: "Dune".into(),
                read: true,
            }],
        );
        assert!(library.find("a").unwrap().read);
        assert!(!library.is_dirty(), "Add to Read saves the library");
        assert_eq!(
            state.toast.as_ref().map(|t| t.text.as_str()),
            Some("Added “Dune” to Read.")
        );
        assert_eq!(
            Library::load_from(&dir.path).find("a").unwrap().read,
            true,
            "Add to Read is persisted"
        );

        // Reading on afterwards, including the last page, keeps it in Read.
        assert!(library.mark_opened("a", 99, 100));
        library.save().unwrap();
        assert!(
            library.find("a").unwrap().read,
            "reading after Add to Read keeps the book in Read"
        );
        assert_eq!(library.find("a").unwrap().progress_page, 99);

        // Right-click → "Remove from Read": clears the flag, keeps progress, saves.
        state.apply_ops(
            &mut library,
            vec![LibraryOp::SetRead {
                id: "a".into(),
                title: "Dune".into(),
                read: false,
            }],
        );
        assert!(!library.find("a").unwrap().read);
        assert!(!library.is_dirty(), "Remove from Read saves the library");
        assert_eq!(
            state.toast.as_ref().map(|t| t.text.as_str()),
            Some("Removed “Dune” from Read.")
        );
        let reloaded = Library::load_from(&dir.path);
        let a = reloaded.find("a").unwrap();
        assert!(!a.read, "Remove from Read is persisted");
        assert_eq!(
            a.progress_page, 99,
            "removing from Read keeps reading progress"
        );
        assert_eq!(a.progress_total, 100);
        assert!(
            a.last_read_at.is_some(),
            "removing from Read keeps the last-read time"
        );

        // Later reading at the end still never re-adds the book to Read.
        assert!(library.mark_opened("a", 99, 100));
        library.save().unwrap();
        assert!(
            !Library::load_from(&dir.path).find("a").unwrap().read,
            "reading after Remove from Read never re-adds the book"
        );
    }

    #[test]
    fn active_category_only_reports_custom_categories() {
        let mut state = LibraryUi::new();
        assert_eq!(
            state.active_category(),
            None,
            "All is the default built-in view"
        );
        for filter in [
            LibraryFilter::All,
            LibraryFilter::RecentlyRead,
            LibraryFilter::Favorites,
            LibraryFilter::Read,
            LibraryFilter::Deleted,
        ] {
            state.filter = filter;
            assert_eq!(state.active_category(), None);
        }
        state.filter = LibraryFilter::Category("My Shelf".into());
        assert_eq!(state.active_category(), Some("My Shelf"));
    }

    #[test]
    fn add_books_button_emits_action_from_builtin_and_custom_category_views() {
        let dir = TempDir::new("add-action");
        let colors = ThemeColors::preset(ThemePreset::Day);
        let mut state = LibraryUi::new();
        let mut library = Library::load_from(&dir.path);
        library.add_category("My Shelf").unwrap();
        // One existing uncategorised book keeps the library non-empty, so the
        // empty shelf (not the empty library) is what the category view shows.
        library.data.books.push(book(
            "existing",
            "Existing Book",
            "Someone",
            dir.path.join("missing.epub"),
        ));
        library.save().unwrap();
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let size = (1100.0, 720.0);
        let mut time = 1.0;
        let _ = frame_input(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            time,
            size,
            vec![],
        );
        time += 0.05;

        // Built-in All view: the real + Add books button emits the plain action.
        let (_, output) = frame_input(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            time,
            size,
            vec![],
        );
        let add_pos = *text_centers(&output, "+ Add books")
            .first()
            .expect("the toolbar + Add books button must be painted");
        assert_eq!(state.active_category(), None);
        time += 0.05;
        let (actions, new_time) = click_at(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            time,
            size,
            add_pos,
        );
        time = new_time;
        assert_eq!(
            actions,
            vec![LibraryAction::AddBooks],
            "clicking + Add books in All must request the host picker"
        );
        assert_eq!(state.active_category(), None);
        assert_eq!(
            library.data.books.len(),
            1,
            "the UI only emits the action; the host adds books"
        );

        // A real click on the custom category row selects it and emits nothing.
        let (_, output) = frame_input(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            time,
            size,
            vec![],
        );
        let cat_pos = *text_centers(&output, "My Shelf")
            .first()
            .expect("the custom category row must be painted");
        time += 0.05;
        let (actions, new_time) = click_at(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            time,
            size,
            cat_pos,
        );
        time = new_time;
        assert!(
            actions.is_empty(),
            "selecting a category alone emits no host action: {actions:?}"
        );
        assert_eq!(state.active_category(), Some("My Shelf"));
        let (_, output) = frame_input(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            time,
            size,
            vec![],
        );
        assert!(
            !text_centers(&output, "“My Shelf” is empty").is_empty(),
            "the empty custom shelf is shown"
        );
        time += 0.05;

        // The toolbar button is still available inside the custom category and
        // emits the action while active_category() reports the shelf.
        let add_pos = *text_centers(&output, "+ Add books")
            .first()
            .expect("+ Add books must stay available inside a custom category");
        let (actions, _) = click_at(
            &ctx,
            &mut state,
            &mut library,
            &colors,
            false,
            time,
            size,
            add_pos,
        );
        assert_eq!(
            actions,
            vec![LibraryAction::AddBooks],
            "Add books must work from inside a custom category"
        );
        assert_eq!(state.active_category(), Some("My Shelf"));
    }
}

// Test-only helper constructor lives outside the production impl block to keep
// the public surface small.
#[cfg(test)]
impl Library {
    fn from_test_data(dir: &Path) -> Library {
        let mut lib = Library::load_from(dir);
        lib.data = crate::library::LibraryData {
            version: library::LIBRARY_VERSION,
            categories: vec!["Sci-Fi".into(), "Classics".into(), "Empty".into()],
            books: Vec::new(),
        };
        let mk = |id: &str, title: &str, author: &str| LibraryBook {
            id: id.into(),
            path: PathBuf::from(format!("C:/ketab-ui-tests/{id}.epub")),
            title: title.into(),
            author: author.into(),
            kind: "EPUB".into(),
            added_at: 100,
            ..Default::default()
        };
        let mut a = mk("a", "Dune", "Frank Herbert");
        a.favorite = true;
        a.last_read_at = Some(500);
        a.progress_page = 3;
        a.progress_total = 10;
        a.categories = vec!["Sci-Fi".into(), "Classics".into()];
        let mut b = mk("b", "Book 2", "Ann Leckie");
        b.read = true;
        b.last_read_at = Some(700);
        b.categories = vec!["Sci-Fi".into()];
        let mut c = mk("c", "Gone", "Someone");
        c.deleted = true;
        c.categories = vec!["Classics".into()];
        let d = mk("d", "Untouched", "");
        lib.data.books = vec![a, b, c, d];
        lib.data.sanitize();
        lib
    }
}
