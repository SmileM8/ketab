//! The per-document sidebar panel: Contents / Notes / Bookmarks.
//!
//! The panel is purely presentational plus the small draft state machine for
//! the note editor. Persistence lives in [`crate::annotations`]; this module
//! only ever talks to an `AnnotationStore` handed in by the reader, so notes
//! and bookmarks keep working whether or not the optional library is enabled.
//!
//! Saved context: the reader passes the current [`MarkContext`] (a snapshot
//! of the typography in effect plus the engine's optional semantic anchor
//! token) to [`DocPanelUi::show`]. Writing or editing a note and adding a
//! bookmark attach that context automatically. Clicking a note or bookmark in
//! the lists returns the saved context in [`DocPanelOutput::jump`] (alongside
//! the plain page index in `jump_to`), so the reader can restore the saved
//! typography and resolve the anchor before falling back to the page index.
//!
//! Autosave model:
//! * Every keystroke is mirrored into the store immediately (`set_note`), so
//!   nothing the user typed exists only inside the widget.
//! * While edits are unsaved the panel also keeps a cheap snapshot ("mirror")
//!   of the store. `toggle_tab` has no store parameter but still needs to
//!   flush when it closes the panel; it saves that mirror.
//! * A real save is attempted ~450 ms after the last edit; a repaint is
//!   requested ~600 ms after each edit to drive the timer. Failed saves keep
//!   the store dirty and retry every ~500 ms, with the error shown in the UI.
//! * `flush(store)` commits any lingering draft and saves pending changes.
//!   The reader calls it before switching documents and on shutdown.

use crate::annotations::{AnnotationStore, MarkContext, SavedTypography};
use crate::theme::{luma, mix_rgb, ThemeColors};
use crate::toc::TocEntry;
use eframe::egui;
use std::time::{Duration, Instant};

const PANEL_ID: &str = "ketab-doc-panel";
const PANEL_DEFAULT_WIDTH: f32 = 286.0;
const PANEL_MIN_WIDTH: f32 = 230.0;
const PANEL_MAX_WIDTH: f32 = 440.0;
/// Quiet period after the last edit before the draft is written to disk.
const AUTOSAVE_DELAY: Duration = Duration::from_millis(450);
/// Repaint requested after an edit so the debounce can elapse and save.
const AUTOSAVE_REPAINT: Duration = Duration::from_millis(600);
/// Delay before retrying a failed save.
const RETRY_DELAY: Duration = Duration::from_millis(500);
/// Maximum preview length for a note card in the "all notes" list.
const NOTE_PREVIEW_CHARS: usize = 80;
/// Maximum preview length for a note snippet under a bookmark.
const BOOKMARK_PREVIEW_CHARS: usize = 64;

/// The three views of the document sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelTab {
    Contents,
    Notes,
    Bookmarks,
}

impl PanelTab {
    pub fn label(self) -> &'static str {
        match self {
            PanelTab::Contents => "Contents",
            PanelTab::Notes => "Notes",
            PanelTab::Bookmarks => "Bookmarks",
        }
    }
}

/// Which kind of sidebar row produced a [`DocJump`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JumpKind {
    /// A table-of-contents entry (no saved context).
    Contents,
    /// A saved note in the Notes list.
    Note,
    /// A saved bookmark in the Bookmarks list.
    Bookmark,
}

/// A jump request produced by clicking a row in the document panel.
#[derive(Clone, Debug, PartialEq)]
pub struct DocJump {
    /// Target page (zero-based); always the same value as
    /// [`DocPanelOutput::jump_to`].
    pub page: usize,
    /// Which list the clicked row came from.
    pub kind: JumpKind,
    /// Typography saved with the clicked note/bookmark. `None` for Contents
    /// rows and for legacy notes/bookmarks stored without context.
    pub typography: Option<SavedTypography>,
    /// Semantic anchor token saved with the clicked note/bookmark. Opaque
    /// here: handed back exactly as stored. `None` for Contents rows and for
    /// legacy notes/bookmarks stored without an anchor.
    pub anchor: Option<String>,
}

/// What the reader asked the panel to do this frame.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct DocPanelOutput {
    /// A page the user clicked in Contents, Notes or Bookmarks (zero-based).
    pub jump_to: Option<usize>,
    /// Rich form of the same click: target page, source kind and the clicked
    /// note/bookmark's saved context. Present whenever `jump_to` is present.
    pub jump: Option<DocJump>,
}

impl DocPanelOutput {
    /// Record a click on a table-of-contents entry.
    fn jump_to_contents(&mut self, page: usize) {
        self.jump_to = Some(page);
        self.jump = Some(DocJump {
            page,
            kind: JumpKind::Contents,
            typography: None,
            anchor: None,
        });
    }

    /// Record a click on a saved note or bookmark. The payload carries the
    /// saved typography and anchor of that mark (both `None` for legacy
    /// marks); notes and bookmarks on the same page keep separate contexts.
    fn jump_to_mark(
        &mut self,
        store: &AnnotationStore,
        doc_key: &str,
        kind: JumpKind,
        page: usize,
    ) {
        let context = match kind {
            JumpKind::Note => store.note_context(doc_key, page),
            JumpKind::Bookmark => store.bookmark_context(doc_key, page),
            JumpKind::Contents => None,
        };
        self.jump_to = Some(page);
        self.jump = Some(DocJump {
            page,
            kind,
            typography: context.and_then(|ctx| ctx.typography.clone()),
            anchor: context.and_then(|ctx| ctx.anchor.clone()),
        });
    }
}

/// Colours derived from the active `ThemeColors` for the panel's widgets.
///
/// Text colours are tuned separately from the raw palette so small captions
/// and accent-coloured rows stay readable on every bundled theme.
#[derive(Clone, Copy)]
struct ThemePalette {
    chrome: egui::Color32,
    card: egui::Color32,
    text: egui::Color32,
    muted: egui::Color32,
    accent: egui::Color32,
    accent_text: egui::Color32,
    on_accent: egui::Color32,
    border: egui::Color32,
    hover_bg: egui::Color32,
    tint: egui::Color32,
    selection: egui::Color32,
    error: egui::Color32,
}

impl ThemePalette {
    fn from_theme(colors: &ThemeColors) -> Self {
        let dark = luma(colors.chrome) < 0.5;
        let accent = ThemeColors::egui_color(colors.accent);
        // Same rule as the rest of the app: dark text on a light accent,
        // white on a dark accent.
        let on_accent = if luma(colors.accent) > 0.55 {
            egui::Color32::from_rgb(22, 19, 15)
        } else {
            egui::Color32::from_rgb(255, 255, 255)
        };
        // On light themes the raw muted/accent colours are a little thin for
        // 11-13 px text, so nudge them toward the body text colour.
        let muted_rgb = if dark {
            colors.muted
        } else {
            mix_rgb(colors.muted, colors.text, 0.22)
        };
        let accent_text_rgb = if dark {
            colors.accent
        } else {
            mix_rgb(colors.accent, colors.text, 0.22)
        };
        Self {
            chrome: ThemeColors::egui_color(colors.chrome),
            card: ThemeColors::egui_color(colors.card),
            text: ThemeColors::egui_color(colors.text),
            muted: ThemeColors::egui_color(muted_rgb),
            accent,
            accent_text: ThemeColors::egui_color(accent_text_rgb),
            on_accent,
            border: ThemeColors::egui_color(mix_rgb(
                colors.chrome,
                colors.muted,
                if dark { 0.38 } else { 0.30 },
            )),
            hover_bg: ThemeColors::egui_color(mix_rgb(
                colors.card,
                colors.accent,
                if dark { 0.12 } else { 0.08 },
            )),
            tint: ThemeColors::egui_color(mix_rgb(
                colors.chrome,
                colors.accent,
                if dark { 0.20 } else { 0.12 },
            )),
            selection: ThemeColors::with_alpha(colors.accent, if dark { 110 } else { 80 }),
            error: if dark {
                egui::Color32::from_rgb(255, 150, 138)
            } else {
                egui::Color32::from_rgb(185, 40, 32)
            },
        }
    }
}

/// Sidebar state, including the unsaved draft of the page being edited.
pub struct DocPanelUi {
    pub open: bool,
    pub active: PanelTab,
    /// Live contents of the note editor for `(bound_key, bound_page)`.
    draft: String,
    /// Which document/page `draft` belongs to; `None` until first shown and
    /// after [`DocPanelUi::reset_for_document`].
    bound_key: Option<String>,
    bound_page: usize,
    /// The store has changes that are not confirmed on disk yet.
    dirty: bool,
    /// When the last edit (or failed save) happened; drives the debounce.
    last_edit: Option<Instant>,
    /// Last save failure, shown in the panel until a save succeeds.
    save_error: Option<String>,
    /// Snapshot of the store kept only while `dirty`; lets `toggle_tab`
    /// flush without a store handle. Cleared as soon as a save succeeds.
    mirror: Option<AnnotationStore>,
    /// Current reading context most recently handed to [`DocPanelUi::show`].
    /// Attached when this panel writes/refreshes a note or adds a bookmark.
    mark_context: MarkContext,
}

impl Default for DocPanelUi {
    fn default() -> Self {
        Self::new()
    }
}

impl DocPanelUi {
    pub fn new() -> Self {
        Self {
            open: false,
            active: PanelTab::Contents,
            draft: String::new(),
            bound_key: None,
            bound_page: 0,
            dirty: false,
            last_edit: None,
            save_error: None,
            mirror: None,
            mark_context: MarkContext::default(),
        }
    }

    /// Top-bar tab button behaviour: clicking the active tab of an open panel
    /// closes it (flushing a pending draft); any other click opens the panel
    /// on that tab.
    pub fn toggle_tab(&mut self, tab: PanelTab) {
        if self.open && self.active == tab {
            self.open = false;
            // No store handle is available here. Every edit was mirrored
            // into `mirror`, so that snapshot can be written directly. If it
            // fails, `dirty` stays set and the next show/flush retries.
            self.flush_pending_without_store();
        } else {
            self.open = true;
            self.active = tab;
        }
    }

    /// Draw the sidebar and run the debounced autosave.
    ///
    /// Call before the reader's `CentralPanel` whenever the panel is open.
    /// `current_page` is zero-based and `page_count` is the number of pages.
    /// Inconsistent inputs (empty document, page past the end) are clamped for
    /// labels and drafts and never panic.
    ///
    /// `mark_context` is the reader's current saved-mark context: a snapshot
    /// of the typography in effect plus the engine's optional semantic anchor
    /// token for the current reading position. It is stored with a note
    /// whenever the user writes or edits note text here (refreshing the
    /// note's context to the settings the edit was made under) and with a
    /// bookmark when the Bookmarks tab adds one. Viewing or flushing an
    /// untouched note never rewrites its saved context. Pass
    /// `&MarkContext::default()` when there is nothing to save (for example
    /// for fixed-layout documents); empty contexts are not stored.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        store: &mut AnnotationStore,
        doc_key: &str,
        toc: &[TocEntry],
        current_page: usize,
        page_count: usize,
        colors: &ThemeColors,
        mark_context: &MarkContext,
    ) -> DocPanelOutput {
        let mut output = DocPanelOutput::default();
        self.mark_context = mark_context.clone();
        if !self.open {
            return output;
        }

        // Defensive clamp: valid input passes through untouched.
        let total_pages = page_count.max(1);
        let page = current_page.min(total_pages - 1);

        // Bind the editor to this document/page. The outgoing draft is
        // already mirrored in `store` under its own key/page, so a dirty
        // pending save can be flushed first; the old draft is never copied
        // into the new page's note.
        let stored_note = store.note(doc_key, page);
        if self.bound_key.as_deref() != Some(doc_key) || self.bound_page != page {
            if self.dirty {
                self.save_store_now(store);
            }
            self.draft = stored_note;
            self.bound_key = Some(doc_key.to_owned());
            self.bound_page = page;
        } else if self.dirty {
            // A pending local draft always wins over a copy that was changed
            // elsewhere in the meantime. Mirror it back so the editor, list
            // and autosave all agree on the text the user is looking at.
            if stored_note != self.draft {
                store.set_note_with_context(doc_key, page, &self.draft, &self.mark_context);
            }
        } else if !self.dirty
            && self.draft != stored_note
            && !(self.draft.trim().is_empty() && stored_note.trim().is_empty())
        {
            // Nothing unsaved locally, so follow the store if it changed
            // behind our back while the panel was closed (for example the
            // reader reloaded annotations from disk). A whitespace-only
            // draft counts as equal to an absent note, so someone typing
            // spaces into an empty page never has their draft erased.
            self.draft = stored_note;
        }

        let palette = ThemePalette::from_theme(colors);
        let frame = egui::Frame::NONE
            .fill(palette.chrome)
            .inner_margin(egui::Margin::symmetric(12, 10));
        egui::SidePanel::left(PANEL_ID)
            .resizable(true)
            .default_width(PANEL_DEFAULT_WIDTH)
            .min_width(PANEL_MIN_WIDTH)
            .max_width(PANEL_MAX_WIDTH)
            .frame(frame)
            .show(ctx, |ui| {
                self.panel_contents(
                    ui,
                    store,
                    doc_key,
                    toc,
                    page,
                    total_pages,
                    &palette,
                    &mut output,
                );
            });

        // Debounced autosave. Runs after drawing so a status change is picked
        // up on the immediate follow-up repaint.
        if self.dirty {
            let elapsed = self
                .last_edit
                .map(|t| t.elapsed())
                .unwrap_or(AUTOSAVE_DELAY);
            if elapsed >= AUTOSAVE_DELAY {
                self.save_store_now(store);
                if self.dirty {
                    ctx.request_repaint_after(RETRY_DELAY);
                } else {
                    // The frame just drawn still said "Saving..."; repaint so
                    // it flips to "Saved" even if no further input arrives.
                    ctx.request_repaint();
                }
            } else {
                ctx.request_repaint_after(
                    (AUTOSAVE_DELAY - elapsed).max(Duration::from_millis(16)),
                );
            }
        }

        output
    }

    /// Commit the live draft into the store and write it to disk if anything
    /// is pending. Safe to call when nothing changed. Errors are kept in the
    /// panel state (`dirty` stays true) so a later call can retry.
    pub fn flush(&mut self, store: &mut AnnotationStore) {
        let mut stored_changed = false;
        if let Some(key) = self.bound_key.clone() {
            let page = self.bound_page;
            // Only hand over the current context when the draft differs from
            // what is stored. Flushing an untouched note (which may be a
            // legacy note or have been saved under different typography) must
            // not rewrite the context it was saved with.
            if store.note(&key, page) != self.draft {
                stored_changed =
                    store.set_note_with_context(&key, page, &self.draft, &self.mark_context);
            }
            if stored_changed {
                self.dirty = true;
                if let Some(mirror) = self.mirror.as_mut() {
                    mirror.set_note_with_context(&key, page, &self.draft, &self.mark_context);
                }
            }
        }
        if stored_changed || self.dirty {
            self.save_store_now(store);
        }
    }

    /// Forget all draft state when the reader switches documents.
    ///
    /// This takes no store, so it cannot save anything itself. The draft is
    /// mirrored into the store on every edit, and the caller is expected to
    /// call [`DocPanelUi::flush`] before changing documents (and on shutdown);
    /// that is what writes pending edits to disk. `reset_for_document` simply
    /// clears the draft, binding, dirty flag, error, mirror and the remembered
    /// current mark context, so the next `show` loads the new document's note
    /// from the store and takes its context from the caller. It never writes
    /// the old draft to the new document's key. `open` and `active` are kept,
    /// although the reader will normally set `open = false` itself.
    pub fn reset_for_document(&mut self) {
        self.draft.clear();
        self.bound_key = None;
        self.bound_page = 0;
        self.dirty = false;
        self.last_edit = None;
        self.save_error = None;
        self.mirror = None;
        self.mark_context = MarkContext::default();
    }

    /// Save every pending change in `store`. On success the store is clean;
    /// on failure the error is recorded and the store stays dirty so the
    /// debounce timer retries. Also refreshes `mirror` so a failed save does
    /// not lose the edits if the panel is then closed without its store.
    fn save_store_now(&mut self, store: &AnnotationStore) -> bool {
        match store.save() {
            Ok(()) => {
                self.dirty = false;
                self.last_edit = None;
                self.save_error = None;
                self.mirror = None;
                true
            }
            Err(err) => {
                self.save_error = Some(err);
                self.dirty = true;
                self.last_edit = Some(Instant::now());
                self.mirror = Some(store.clone());
                false
            }
        }
    }

    /// Store-less flush used by `toggle_tab` when it closes the panel.
    fn flush_pending_without_store(&mut self) {
        if !self.dirty {
            return;
        }
        let result = self.mirror.as_ref().map(|mirror| mirror.save());
        match result {
            Some(Ok(())) => {
                self.dirty = false;
                self.last_edit = None;
                self.save_error = None;
                self.mirror = None;
            }
            Some(Err(err)) => {
                self.save_error = Some(err);
            }
            None => {
                // Nothing to flush from (invariant: dirty implies a mirror).
                // Keep `dirty` so a later flush(store) can still save.
            }
        }
    }

    /// Called when the note editor changed: mirror the draft into the store
    /// (with the current mark context) and mark it pending save. See the
    /// module docs for the autosave model. Whitespace-only drafts remove the
    /// note and its context through the store.
    fn on_draft_changed(&mut self, store: &mut AnnotationStore, doc_key: &str, page: usize) {
        let stored_changed =
            store.set_note_with_context(doc_key, page, &self.draft, &self.mark_context);
        if stored_changed {
            self.dirty = true;
            if self.mirror.is_none() {
                // First unsaved edit in this batch: snapshot the store, which
                // already contains this edit, for toggle_tab's flush.
                self.mirror = Some(store.clone());
            }
        }
        if stored_changed || self.dirty {
            if let Some(mirror) = self.mirror.as_mut() {
                mirror.set_note_with_context(doc_key, page, &self.draft, &self.mark_context);
            }
            self.last_edit = Some(Instant::now());
        }
    }

    /// Delete the note on `target_page` from the list. `current_page` is the
    /// page the editor is bound to. Saves immediately.
    fn remove_note(
        &mut self,
        store: &mut AnnotationStore,
        doc_key: &str,
        current_page: usize,
        target_page: usize,
    ) {
        if !store.set_note(doc_key, target_page, "") {
            return;
        }
        if target_page == current_page {
            // The note on the page being edited was removed: clear the editor
            // too. (If a draft was pending it was mirrored and is now gone
            // from the store as well.)
            self.draft.clear();
            if let Some(mirror) = self.mirror.as_mut() {
                mirror.set_note(doc_key, target_page, "");
            }
        }
        // The removal itself is an unsaved store change; reuse the common
        // save/retry/error path.
        self.dirty = true;
        self.save_store_now(store);
    }

    /// Toggle the bookmark on `page` and save immediately. Adding attaches the
    /// current mark context; removing clears the bookmark's saved context.
    /// Returns the new bookmark state.
    fn toggle_current_bookmark(
        &mut self,
        store: &mut AnnotationStore,
        doc_key: &str,
        page: usize,
    ) -> bool {
        let now_bookmarked = store.toggle_bookmark_with_context(doc_key, page, &self.mark_context);
        self.dirty = true;
        self.save_store_now(store);
        now_bookmarked
    }

    /// Remove the bookmark on `page` from the list and save immediately.
    fn remove_bookmark_on_page(&mut self, store: &mut AnnotationStore, doc_key: &str, page: usize) {
        store.set_bookmark(doc_key, page, false);
        self.dirty = true;
        self.save_store_now(store);
    }

    #[allow(clippy::too_many_arguments)]
    fn panel_contents(
        &mut self,
        ui: &mut egui::Ui,
        store: &mut AnnotationStore,
        doc_key: &str,
        toc: &[TocEntry],
        page: usize,
        total_pages: usize,
        p: &ThemePalette,
        output: &mut DocPanelOutput,
    ) {
        apply_style(ui, p);

        // ---- Header: small muted label on the left, close on the right ----
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("DOCUMENT")
                    .size(10.5)
                    .strong()
                    .color(p.muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let close = ui.add(
                    egui::Button::new(egui::RichText::new("×").size(17.0).color(p.muted))
                        .fill(egui::Color32::TRANSPARENT)
                        .stroke(egui::Stroke::NONE)
                        .corner_radius(egui::CornerRadius::same(6))
                        .min_size(egui::vec2(24.0, 24.0)),
                );
                if close.hovered() {
                    ui.painter().rect_stroke(
                        close.rect,
                        egui::CornerRadius::same(6),
                        egui::Stroke::new(1.0_f32, p.accent),
                        egui::StrokeKind::Inside,
                    );
                } else if close.has_focus() {
                    ui.painter().rect_stroke(
                        close.rect.expand(1.0),
                        egui::CornerRadius::same(7),
                        egui::Stroke::new(1.5_f32, p.accent),
                        egui::StrokeKind::Inside,
                    );
                }
                if close.on_hover_text("Close panel").clicked() {
                    // Closing from inside the panel has a store handle, so
                    // pending edits can be written for real right now.
                    self.flush(store);
                    self.open = false;
                }
            });
        });

        // ---- Tabs as custom pill buttons (wrap when the panel is narrow) ----
        ui.add_space(6.0);
        let mut clicked_tab: Option<PanelTab> = None;
        ui.horizontal_wrapped(|ui| {
            for tab in [PanelTab::Contents, PanelTab::Notes, PanelTab::Bookmarks] {
                let selected = self.active == tab;
                let response = pill_tab(ui, p, tab, selected);
                if response.clicked() {
                    clicked_tab = Some(tab);
                }
            }
        });
        if let Some(tab) = clicked_tab {
            // Clicking inside the panel only switches tabs; re-clicking the
            // active pill keeps the panel open (the top bar closes it).
            self.active = tab;
        }

        // ---- Save errors, visible on every tab ----
        if let Some(err) = self.save_error.clone() {
            ui.add_space(6.0);
            let message = format!("Couldn't save annotations: {err}");
            ui.add(egui::Label::new(egui::RichText::new(message).size(11.5).color(p.error)).wrap())
                .on_hover_text(
                    "Your changes are still kept in memory. Ketab retries saving automatically.",
                );
        }

        ui.add_space(8.0);
        match self.active {
            PanelTab::Contents => contents_tab(ui, toc, page, p, output),
            PanelTab::Notes => self.notes_tab(ui, store, doc_key, page, total_pages, p, output),
            PanelTab::Bookmarks => self.bookmarks_tab(ui, store, doc_key, page, p, output),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn notes_tab(
        &mut self,
        ui: &mut egui::Ui,
        store: &mut AnnotationStore,
        doc_key: &str,
        page: usize,
        total_pages: usize,
        p: &ThemePalette,
        output: &mut DocPanelOutput,
    ) {
        ui.label(
            egui::RichText::new(format!("Note on page {} of {}", page + 1, total_pages))
                .size(14.5)
                .strong()
                .color(p.text),
        );
        ui.add_space(1.0);
        ui.add(
            egui::Label::new(
                egui::RichText::new("Saved to this page automatically.")
                    .size(11.5)
                    .color(p.muted),
            )
            .wrap(),
        );
        ui.add_space(5.0);

        let editor = ui.add(
            egui::TextEdit::multiline(&mut self.draft)
                .hint_text(egui::RichText::new("Write a note for this page...").color(p.muted))
                .desired_width(f32::INFINITY)
                .desired_rows(5)
                // One editor state per document/page: moving to another page
                // starts with a fresh cursor instead of reusing an old range.
                .id_salt(("ketab_note_editor", doc_key, page))
                .text_color(p.text)
                .background_color(p.card)
                .margin(egui::Margin::symmetric(9, 8)),
        );
        if editor.changed() {
            self.on_draft_changed(store, doc_key, page);
            if self.dirty {
                // 600 ms is comfortably past the 450 ms save threshold, so
                // the follow-up frame actually writes the note.
                ui.ctx().request_repaint_after(AUTOSAVE_REPAINT);
            }
        }

        // ---- Save status: a subtle dot + "Saving..." / "Saved" ----
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(7.0, 7.0), egui::Sense::hover());
            let dot = if self.dirty { p.muted } else { p.accent };
            ui.painter().circle_filled(rect.center(), 2.5, dot);
            let status = if self.dirty { "Saving..." } else { "Saved" };
            ui.label(egui::RichText::new(status).size(11.5).color(p.muted))
                .on_hover_text("Notes are saved automatically to this document's annotations.");
        });

        // ---- All notes in this book ----
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);
        let notes = store.notes(doc_key);
        heading_with_count(ui, p, "All notes in this book", notes.len());
        ui.add_space(4.0);
        if notes.is_empty() {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "No notes yet. Add one above and it will stay attached to this page.",
                    )
                    .size(12.5)
                    .color(p.muted),
                )
                .wrap(),
            );
            return;
        }

        let remaining = (ui.available_height() - 4.0).max(96.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height(remaining)
            .id_salt("ketab_notes_scroll")
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                let mut deleted: Option<usize> = None;
                for (note_page, text) in &notes {
                    let action = note_card(ui, p, *note_page, text, *note_page == page);
                    if action.jump {
                        output.jump_to_mark(store, doc_key, JumpKind::Note, *note_page);
                    }
                    if action.remove {
                        deleted = Some(*note_page);
                    }
                }
                if let Some(target) = deleted {
                    self.remove_note(store, doc_key, page, target);
                    // The status line and error banner were drawn above; a
                    // follow-up frame shows the result (and any error).
                    ui.ctx().request_repaint();
                }
            });
    }

    fn bookmarks_tab(
        &mut self,
        ui: &mut egui::Ui,
        store: &mut AnnotationStore,
        doc_key: &str,
        page: usize,
        p: &ThemePalette,
        output: &mut DocPanelOutput,
    ) {
        ui.label(
            egui::RichText::new(format!("Page {}", page + 1))
                .size(14.5)
                .strong()
                .color(p.text),
        );
        ui.add_space(6.0);

        let bookmarked = store.is_bookmarked(doc_key, page);
        let label = if bookmarked {
            "Remove bookmark from this page"
        } else {
            "Bookmark this page"
        };
        let (fill, border, fg, ring) = if bookmarked {
            (p.tint, p.accent, p.accent_text, p.accent)
        } else {
            (p.accent, p.accent, p.on_accent, p.on_accent)
        };
        let width = ui.available_width().max(0.0);
        let button = ui.add(
            egui::Button::new(egui::RichText::new(label).size(13.0).strong().color(fg))
                .fill(fill)
                .stroke(egui::Stroke::new(1.0_f32, border))
                .corner_radius(egui::CornerRadius::same(9))
                .min_size(egui::vec2(width, 36.0))
                .wrap(),
        );
        if button.hovered() || button.has_focus() {
            ui.painter().rect_stroke(
                button.rect,
                egui::CornerRadius::same(9),
                egui::Stroke::new(if button.has_focus() { 1.5_f32 } else { 1.0_f32 }, ring),
                egui::StrokeKind::Inside,
            );
        }
        let tooltip = if bookmarked {
            "Remove the bookmark from the current page"
        } else {
            "Bookmark the current page so you can jump back to it"
        };
        if button.on_hover_text(tooltip).clicked() {
            self.toggle_current_bookmark(store, doc_key, page);
            ui.ctx().request_repaint();
        }

        ui.add_space(5.0);
        ui.add(
            egui::Label::new(
                egui::RichText::new("Bookmarked pages are saved with this document.")
                    .size(11.5)
                    .color(p.muted),
            )
            .wrap(),
        );

        // ---- Bookmarks in this book ----
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);
        let marks = store.bookmarks(doc_key);
        heading_with_count(ui, p, "Bookmarks in this book", marks.len());
        ui.add_space(4.0);
        if marks.is_empty() {
            ui.add(
                egui::Label::new(
                    egui::RichText::new("No bookmarked pages yet.")
                        .size(12.5)
                        .color(p.muted),
                )
                .wrap(),
            );
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "Use the Bookmark button in the toolbar or the button above.",
                    )
                    .size(11.5)
                    .color(p.muted),
                )
                .wrap(),
            );
            return;
        }

        let remaining = (ui.available_height() - 4.0).max(96.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height(remaining)
            .id_salt("ketab_bookmarks_scroll")
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 5.0;
                let mut removed: Option<usize> = None;
                for mark in &marks {
                    let note = store.note(doc_key, *mark);
                    let action = bookmark_row(ui, p, *mark, &note, *mark == page);
                    if action.jump {
                        output.jump_to_mark(store, doc_key, JumpKind::Bookmark, *mark);
                    }
                    if action.remove {
                        removed = Some(*mark);
                    }
                }
                if let Some(target) = removed {
                    self.remove_bookmark_on_page(store, doc_key, target);
                    ui.ctx().request_repaint();
                }
            });
    }
}

/// Apply the theme-derived colours to every egui widget inside the panel.
fn apply_style(ui: &mut egui::Ui, p: &ThemePalette) {
    let style = ui.style_mut();
    let v = &mut style.visuals;
    v.dark_mode = luma_rgb(p.chrome) < 0.5;
    v.override_text_color = Some(p.text);
    v.panel_fill = p.chrome;
    v.window_fill = p.chrome;
    v.window_stroke = egui::Stroke::new(1.0_f32, p.border);
    v.extreme_bg_color = p.card;
    v.faint_bg_color = p.hover_bg;
    v.code_bg_color = p.card;
    v.hyperlink_color = p.accent_text;
    v.warn_fg_color = p.error;
    v.error_fg_color = p.error;
    v.selection.bg_fill = p.selection;
    v.selection.stroke = egui::Stroke::new(1.5_f32, p.accent);
    v.text_cursor.stroke = egui::Stroke::new(2.0_f32, p.accent);

    let rounded = egui::CornerRadius::same(8);
    v.widgets.noninteractive.bg_fill = p.chrome;
    v.widgets.noninteractive.weak_bg_fill = p.chrome;
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, p.border);
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, p.text);
    v.widgets.noninteractive.corner_radius = rounded;
    v.widgets.noninteractive.expansion = 0.0;

    v.widgets.inactive.bg_fill = p.card;
    v.widgets.inactive.weak_bg_fill = p.card;
    v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, p.border);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, p.text);
    v.widgets.inactive.corner_radius = rounded;
    v.widgets.inactive.expansion = 0.0;

    v.widgets.hovered.bg_fill = p.hover_bg;
    v.widgets.hovered.weak_bg_fill = p.hover_bg;
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, p.accent);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0_f32, p.text);
    v.widgets.hovered.corner_radius = rounded;
    v.widgets.hovered.expansion = 0.0;

    v.widgets.active.bg_fill = p.hover_bg;
    v.widgets.active.weak_bg_fill = p.hover_bg;
    v.widgets.active.bg_stroke = egui::Stroke::new(1.5_f32, p.accent);
    v.widgets.active.fg_stroke = egui::Stroke::new(1.0_f32, p.text);
    v.widgets.active.corner_radius = rounded;
    v.widgets.active.expansion = 0.0;

    v.widgets.open.bg_fill = p.hover_bg;
    v.widgets.open.weak_bg_fill = p.hover_bg;
    v.widgets.open.bg_stroke = egui::Stroke::new(1.0_f32, p.accent);
    v.widgets.open.fg_stroke = egui::Stroke::new(1.0_f32, p.text);
    v.widgets.open.corner_radius = rounded;
    v.widgets.open.expansion = 0.0;

    style.spacing.button_padding = egui::vec2(7.0, 3.0);
    style.spacing.item_spacing = egui::vec2(6.0, 6.0);
}

/// Luminance of an egui colour, using the same gamma-encoded weights as
/// `theme::luma`.
fn luma_rgb(color: egui::Color32) -> f32 {
    luma([color.r(), color.g(), color.b()])
}

/// One pill in the tab row.
fn pill_tab(ui: &mut egui::Ui, p: &ThemePalette, tab: PanelTab, selected: bool) -> egui::Response {
    let (fill, border, fg) = if selected {
        (p.accent, p.accent, p.on_accent)
    } else {
        (p.card, p.border, p.text)
    };
    let response = ui.add(
        egui::Button::new(
            egui::RichText::new(tab.label())
                .size(12.5)
                .strong()
                .color(fg),
        )
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, border))
        .corner_radius(egui::CornerRadius::same(14))
        .min_size(egui::vec2(0.0, 27.0)),
    );
    if response.has_focus() {
        let ring = if selected { p.on_accent } else { p.accent };
        ui.painter().rect_stroke(
            response.rect.expand(1.5),
            egui::CornerRadius::same(15),
            egui::Stroke::new(if response.hovered() { 1.5_f32 } else { 1.5_f32 }, ring),
            egui::StrokeKind::Inside,
        );
    } else if response.hovered() {
        let ring = if selected { p.on_accent } else { p.accent };
        ui.painter().rect_stroke(
            response.rect,
            egui::CornerRadius::same(14),
            egui::Stroke::new(1.0_f32, ring),
            egui::StrokeKind::Inside,
        );
    }
    response
        .on_hover_text(format!("Show {}", tab.label()))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Small borderless button with a drawn hover/focus ring. Used for the
/// compact row actions ("Page N", "Delete", "Remove"), which are real egui
/// buttons and therefore keyboard focusable and Enter/Space activatable.
#[allow(clippy::too_many_arguments)]
fn ghost_button(
    ui: &mut egui::Ui,
    label: &str,
    size: f32,
    strong: bool,
    color: egui::Color32,
    hover_color: egui::Color32,
    tooltip: impl Into<String>,
) -> egui::Response {
    let mut text = egui::RichText::new(label).size(size).color(color);
    if strong {
        text = text.strong();
    }
    let response = ui.add(
        egui::Button::new(text)
            .fill(egui::Color32::TRANSPARENT)
            .stroke(egui::Stroke::NONE)
            .corner_radius(egui::CornerRadius::same(6)),
    );
    if response.hovered() || response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            egui::CornerRadius::same(6),
            egui::Stroke::new(
                if response.has_focus() {
                    1.5_f32
                } else {
                    1.0_f32
                },
                hover_color,
            ),
            egui::StrokeKind::Inside,
        );
    }
    response
        .on_hover_text(tooltip.into())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Heading on the left, a muted count on the right.
fn heading_with_count(ui: &mut egui::Ui, p: &ThemePalette, title: &str, count: usize) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).size(13.0).strong().color(p.text));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(count.to_string())
                    .size(11.5)
                    .color(p.muted),
            )
            .on_hover_text(format!("{count} in this document"));
        });
    });
}

fn contents_tab(
    ui: &mut egui::Ui,
    toc: &[TocEntry],
    current_page: usize,
    p: &ThemePalette,
    output: &mut DocPanelOutput,
) {
    ui.label(
        egui::RichText::new("Table of contents")
            .size(11.5)
            .color(p.muted),
    );
    if toc.is_empty() {
        ui.add_space(4.0);
        ui.add(
            egui::Label::new(
                egui::RichText::new("No table of contents is available for this document.")
                    .size(12.5)
                    .color(p.muted),
            )
            .wrap(),
        );
        return;
    }
    ui.add_space(2.0);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt("ketab_toc_scroll")
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for entry in toc {
                // No per-row clones here beyond the two text layouts.
                if toc_row(ui, p, entry, entry.page == current_page).clicked() {
                    output.jump_to_contents(entry.page);
                }
            }
        });
}

/// One clickable table-of-contents row: indented, wrapping title on the left
/// and the page number in small muted type on the right.
fn toc_row(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    entry: &TocEntry,
    selected: bool,
) -> egui::Response {
    let indent = (entry.depth.min(6) as f32) * 13.0;
    let width = ui.available_width().max(0.0);
    let page_number = entry.page.saturating_add(1);
    let page_galley = ui.painter().layout_no_wrap(
        page_number.to_string(),
        egui::FontId::proportional(11.0),
        if selected { p.accent_text } else { p.muted },
    );
    let page_size = page_galley.size();
    let title = if entry.title.trim().is_empty() {
        "(Untitled)".to_owned()
    } else {
        entry.title.clone()
    };
    let left = indent + 11.0;
    let right_pad = 8.0;
    let gap = 8.0;
    let title_width = (width - left - right_pad - page_size.x - gap).max(28.0);
    let title_color = if selected { p.accent_text } else { p.text };
    let title_galley = ui.painter().layout(
        title.clone(),
        egui::FontId::proportional(13.0),
        title_color,
        title_width,
    );
    let title_size = title_galley.size();
    let row_height = title_size.y.max(page_size.y) + 12.0;
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(width.max(1.0), row_height), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            true,
            format!("{title}, page {page_number}"),
        )
    });

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let radius = egui::CornerRadius::same(6);
        if selected {
            painter.rect_filled(rect, radius, p.tint);
            let bar = egui::Rect::from_min_size(
                egui::pos2(rect.left() + 3.0, rect.top() + 5.0),
                egui::vec2(3.0, (rect.height() - 10.0).max(2.0)),
            );
            painter.rect_filled(bar, egui::CornerRadius::same(2), p.accent);
        } else if response.hovered() {
            painter.rect_filled(rect, radius, p.hover_bg);
        }
        // Keep a wrapped title inside its column so it can never run under
        // the page number.
        let title_clip = egui::Rect::from_min_max(
            egui::pos2(rect.left(), rect.top()),
            egui::pos2(
                rect.right() - right_pad - page_size.x - gap * 0.5,
                rect.bottom(),
            ),
        )
        .intersect(painter.clip_rect());
        let title_pos = egui::pos2(rect.left() + left, rect.center().y - title_size.y * 0.5);
        painter
            .with_clip_rect(title_clip)
            .galley(title_pos, title_galley, title_color);
        let page_pos = egui::pos2(
            rect.right() - right_pad - page_size.x,
            rect.center().y - page_size.y * 0.5,
        );
        painter.galley(page_pos, page_galley, p.muted);

        if response.has_focus() {
            painter.rect_stroke(
                rect,
                radius,
                egui::Stroke::new(1.5_f32, p.accent),
                egui::StrokeKind::Inside,
            );
        } else if response.hovered() && !selected {
            painter.rect_stroke(
                rect,
                radius,
                egui::Stroke::new(1.0_f32, p.border),
                egui::StrokeKind::Inside,
            );
        }
    }

    response
        .on_hover_text(format!("{title}\nPage {page_number}"))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[derive(Default, Clone, Copy)]
struct RowAction {
    jump: bool,
    remove: bool,
}

/// Collapse runs of whitespace (including line breaks) to single spaces and
/// trim, then shorten to at most `max_chars` characters (including the
/// trailing ellipsis). Counted in `char`s so non-ASCII notes never split a
/// UTF-8 sequence.
fn preview_text(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut out: String = collapsed.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// A rounded card for one note in the "all notes" list. The page label and
/// the preview both jump; "Delete" removes the note.
fn note_card(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    note_page: usize,
    text: &str,
    current: bool,
) -> RowAction {
    let mut action = RowAction::default();
    let page_n = note_page.saturating_add(1);
    let preview = preview_text(text, NOTE_PREVIEW_CHARS);
    egui::Frame::NONE
        .fill(p.tint)
        .stroke(egui::Stroke::new(
            if current { 1.25_f32 } else { 1.0_f32 },
            if current { p.accent } else { p.border },
        ))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(6, 5))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let link = ghost_button(
                    ui,
                    &format!("Page {page_n}"),
                    12.0,
                    true,
                    p.accent_text,
                    p.accent,
                    format!("Go to page {page_n}"),
                );
                if link.clicked() {
                    action.jump = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let delete = ghost_button(
                        ui,
                        "Delete",
                        11.5,
                        false,
                        p.muted,
                        p.error,
                        format!("Delete the note on page {page_n}"),
                    );
                    if delete.clicked() {
                        action.remove = true;
                    }
                });
            });
            if !preview.is_empty() {
                let label = egui::Label::new(egui::RichText::new(preview).size(12.5).color(p.text))
                    .sense(egui::Sense::click())
                    .wrap();
                let response = ui
                    .add(label)
                    .on_hover_text(text.to_owned())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if response.hovered() || response.has_focus() {
                    ui.painter().rect_stroke(
                        response.rect.expand(2.0),
                        egui::CornerRadius::same(4),
                        egui::Stroke::new(
                            if response.has_focus() {
                                1.5_f32
                            } else {
                                1.0_f32
                            },
                            p.accent,
                        ),
                        egui::StrokeKind::Inside,
                    );
                }
                if response.clicked() {
                    action.jump = true;
                }
            }
        });
    action
}

/// A rounded row for one bookmark, with an optional note snippet.
fn bookmark_row(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    mark_page: usize,
    note: &str,
    current: bool,
) -> RowAction {
    let mut action = RowAction::default();
    let page_n = mark_page.saturating_add(1);
    let snippet = preview_text(note, BOOKMARK_PREVIEW_CHARS);
    egui::Frame::NONE
        .fill(p.tint)
        .stroke(egui::Stroke::new(
            if current { 1.25_f32 } else { 1.0_f32 },
            if current { p.accent } else { p.border },
        ))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let link = ghost_button(
                    ui,
                    &format!("Page {page_n}"),
                    12.5,
                    true,
                    p.accent_text,
                    p.accent,
                    format!("Go to page {page_n}"),
                );
                if link.clicked() {
                    action.jump = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let remove = ghost_button(
                        ui,
                        "Remove",
                        11.5,
                        false,
                        p.muted,
                        p.error,
                        format!("Remove the bookmark on page {page_n}"),
                    );
                    if remove.clicked() {
                        action.remove = true;
                    }
                });
            });
            if !snippet.is_empty() {
                let tip = format!("Go to page {page_n}\n\n{note}");
                let label =
                    egui::Label::new(egui::RichText::new(snippet).size(12.0).color(p.muted))
                        .sense(egui::Sense::click())
                        .wrap();
                let response = ui
                    .add(label)
                    .on_hover_text(tip)
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if response.hovered() || response.has_focus() {
                    ui.painter().rect_stroke(
                        response.rect.expand(2.0),
                        egui::CornerRadius::same(4),
                        egui::Stroke::new(
                            if response.has_focus() {
                                1.5_f32
                            } else {
                                1.0_f32
                            },
                            p.accent,
                        ),
                        egui::StrokeKind::Inside,
                    );
                }
                if response.clicked() {
                    action.jump = true;
                }
            }
        });
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemePreset;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let unique = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "ketab-docpanel-{tag}-{}-{unique}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn file(&self, name: &str) -> PathBuf {
            self.path.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn store_in(dir: &TempDir) -> AnnotationStore {
        AnnotationStore::load_from(&dir.file("annotations.json"))
    }

    fn sans_context() -> MarkContext {
        MarkContext::new(
            Some(SavedTypography {
                family: "sans".into(),
                size: 38.0,
                line_spacing: 1.8,
                letter_spacing: 0.6,
                paragraph_spacing: 10.0,
            }),
            Some("epub:v1:anchor:note-42".into()),
        )
    }

    fn other_context() -> MarkContext {
        MarkContext::new(
            Some(SavedTypography {
                family: "mono".into(),
                size: 24.0,
                line_spacing: 1.6,
                letter_spacing: 0.0,
                paragraph_spacing: 6.0,
            }),
            Some("epub:v1:anchor:other-7".into()),
        )
    }

    fn bookmark_context() -> MarkContext {
        MarkContext::new(
            Some(SavedTypography {
                family: "custom:vazir".into(),
                size: 44.0,
                line_spacing: 2.0,
                letter_spacing: 1.25,
                paragraph_spacing: 14.0,
            }),
            Some("epub:v1:anchor:bookmark-9".into()),
        )
    }

    fn sample_toc() -> Vec<TocEntry> {
        vec![
            TocEntry::new("Chapter 1: Beginnings", 0, 0),
            TocEntry::new(
                "A section with a very long title that should wrap cleanly inside the narrowest sidebar without overflowing or hiding its page number",
                0,
                1,
            ),
            TocEntry::new("Subsection 1.1", 1, 2),
            TocEntry::new("Deeply nested aside", 1, 9),
            TocEntry::new("", 2, 0),
            TocEntry::new("Chapter 3", 3, 0),
        ]
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(
        ctx: &egui::Context,
        panel: &mut DocPanelUi,
        store: &mut AnnotationStore,
        key: &str,
        toc: &[TocEntry],
        page: usize,
        page_count: usize,
        colors: &ThemeColors,
    ) -> DocPanelOutput {
        frame_with_context(
            ctx,
            panel,
            store,
            key,
            toc,
            page,
            page_count,
            colors,
            &MarkContext::default(),
        )
    }

    /// Like [`frame`], but hands `context` to [`DocPanelUi::show`] as the
    /// reader's current typography/anchor context.
    #[allow(clippy::too_many_arguments)]
    fn frame_with_context(
        ctx: &egui::Context,
        panel: &mut DocPanelUi,
        store: &mut AnnotationStore,
        key: &str,
        toc: &[TocEntry],
        page: usize,
        page_count: usize,
        colors: &ThemeColors,
        context: &MarkContext,
    ) -> DocPanelOutput {
        frame_on_with(
            ctx, panel, store, key, toc, page, page_count, colors, 900.0, 700.0, context,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn frame_on(
        ctx: &egui::Context,
        panel: &mut DocPanelUi,
        store: &mut AnnotationStore,
        key: &str,
        toc: &[TocEntry],
        page: usize,
        page_count: usize,
        colors: &ThemeColors,
        width: f32,
        height: f32,
    ) -> DocPanelOutput {
        frame_on_with(
            ctx,
            panel,
            store,
            key,
            toc,
            page,
            page_count,
            colors,
            width,
            height,
            &MarkContext::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn frame_on_with(
        ctx: &egui::Context,
        panel: &mut DocPanelUi,
        store: &mut AnnotationStore,
        key: &str,
        toc: &[TocEntry],
        page: usize,
        page_count: usize,
        colors: &ThemeColors,
        width: f32,
        height: f32,
        context: &MarkContext,
    ) -> DocPanelOutput {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, height),
            )),
            ..Default::default()
        };
        let mut out = DocPanelOutput::default();
        let _ = ctx.run(input, |ctx| {
            out = panel.show(ctx, store, key, toc, page, page_count, colors, context);
        });
        out
    }

    /// Run one frame with explicit input events and return both the panel
    /// output and egui's painted output (used to locate clickable rows).
    #[allow(clippy::too_many_arguments)]
    fn frame_raw(
        ctx: &egui::Context,
        panel: &mut DocPanelUi,
        store: &mut AnnotationStore,
        key: &str,
        toc: &[TocEntry],
        page: usize,
        page_count: usize,
        colors: &ThemeColors,
        context: &MarkContext,
        events: Vec<egui::Event>,
    ) -> (DocPanelOutput, egui::FullOutput) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 700.0),
            )),
            events,
            ..Default::default()
        };
        let mut out = DocPanelOutput::default();
        let full = ctx.run(input, |ctx| {
            out = panel.show(ctx, store, key, toc, page, page_count, colors, context);
        });
        (out, full)
    }

    /// Screen-space centres of every text galley painted with exactly `label`
    /// during a frame, including text nested inside shape groups.
    fn text_centers(full: &egui::FullOutput, label: &str) -> Vec<egui::Pos2> {
        fn visit(shape: &egui::Shape, label: &str, centers: &mut Vec<egui::Pos2>) {
            match shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    centers.push(text.visual_bounding_rect().center())
                }
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        visit(shape, label, centers);
                    }
                }
                _ => {}
            }
        }
        let mut centers = Vec::new();
        for clipped in &full.shapes {
            visit(&clipped.shape, label, &mut centers);
        }
        centers
    }

    /// Drive the real `show` UI with pointer events: find the visible text
    /// `label` (lowest on screen when it appears more than once, e.g. the
    /// "Page N" header and the row link), press and release the primary
    /// button on it, and return the output of the frame that handled the click.
    #[allow(clippy::too_many_arguments)]
    fn click_visible_text(
        ctx: &egui::Context,
        panel: &mut DocPanelUi,
        store: &mut AnnotationStore,
        key: &str,
        toc: &[TocEntry],
        page: usize,
        page_count: usize,
        colors: &ThemeColors,
        context: &MarkContext,
        label: &str,
    ) -> DocPanelOutput {
        let (_, full) = frame_raw(
            ctx,
            panel,
            store,
            key,
            toc,
            page,
            page_count,
            colors,
            context,
            Vec::new(),
        );
        let centers = text_centers(&full, label);
        let pos = *centers
            .iter()
            .max_by(|a, b| a.y.total_cmp(&b.y))
            .unwrap_or_else(|| panic!("no visible text {label:?} was painted by the panel"));
        let (out, _) = frame_raw(
            ctx,
            panel,
            store,
            key,
            toc,
            page,
            page_count,
            colors,
            context,
            vec![egui::Event::PointerMoved(pos)],
        );
        assert!(
            out.jump.is_none(),
            "hovering {label:?} must not request a jump"
        );
        let button = egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        };
        let (out, _) = frame_raw(
            ctx,
            panel,
            store,
            key,
            toc,
            page,
            page_count,
            colors,
            context,
            vec![button],
        );
        assert!(
            out.jump.is_none(),
            "pressing {label:?} must not request a jump before release"
        );
        let button = egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        };
        let (out, _) = frame_raw(
            ctx,
            panel,
            store,
            key,
            toc,
            page,
            page_count,
            colors,
            context,
            vec![button],
        );
        out
    }

    #[test]
    fn labels_and_default_state_match_the_contract() {
        assert_eq!(PanelTab::Contents.label(), "Contents");
        assert_eq!(PanelTab::Notes.label(), "Notes");
        assert_eq!(PanelTab::Bookmarks.label(), "Bookmarks");
        let panel = DocPanelUi::new();
        assert!(!panel.open);
        assert_eq!(panel.active, PanelTab::Contents);
        assert!(panel.draft.is_empty());
        assert!(!panel.dirty);
        assert!(panel.save_error.is_none());
        assert_eq!(
            DocPanelOutput::default(),
            DocPanelOutput {
                jump_to: None,
                jump: None
            }
        );
        let from_default = DocPanelUi::default();
        assert!(!from_default.open);
        assert_eq!(from_default.active, PanelTab::Contents);
    }

    #[test]
    fn toggle_tab_opens_switches_and_closes_only_on_the_active_tab() {
        let mut panel = DocPanelUi::new();
        // Closed + active tab = opens (it only closes when already open).
        panel.toggle_tab(PanelTab::Contents);
        assert!(panel.open);
        assert_eq!(panel.active, PanelTab::Contents);
        panel.toggle_tab(PanelTab::Notes);
        assert!(panel.open);
        assert_eq!(panel.active, PanelTab::Notes);
        panel.toggle_tab(PanelTab::Bookmarks);
        assert!(panel.open);
        assert_eq!(panel.active, PanelTab::Bookmarks);
        // Active tab on an open panel closes it.
        panel.toggle_tab(PanelTab::Bookmarks);
        assert!(!panel.open);
        assert_eq!(panel.active, PanelTab::Bookmarks);
        // Opening on a different tab switches without needing two clicks.
        panel.toggle_tab(PanelTab::Notes);
        assert!(panel.open);
        assert_eq!(panel.active, PanelTab::Notes);
    }

    #[test]
    fn renders_every_tab_on_every_theme_for_three_frames() {
        let dir = TempDir::new("smoke");
        let mut store = store_in(&dir);
        let key = "smoke/book.epub";
        let toc = sample_toc();
        let ctx = egui::Context::default();

        for preset in [
            ThemePreset::Day,
            ThemePreset::Night,
            ThemePreset::LightSepia,
            ThemePreset::DarkSepia,
        ] {
            let colors = ThemeColors::preset(preset);
            let mut panel = DocPanelUi::new();

            // While closed the panel draws nothing and never asks for a jump.
            let out = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 4, &colors);
            assert_eq!(out.jump_to, None);
            assert!(!panel.open);

            for tab in [PanelTab::Contents, PanelTab::Notes, PanelTab::Bookmarks] {
                panel.toggle_tab(tab);
                assert!(panel.open);
                for _ in 0..3 {
                    let out = frame(&ctx, &mut panel, &mut store, key, &toc, 1, 4, &colors);
                    assert_eq!(
                        out.jump_to, None,
                        "{tab:?} on {preset:?} must not jump without a click"
                    );
                    assert!(panel.open);
                    assert_eq!(panel.active, tab);
                }
                // Toggling the active tab closes it again.
                panel.toggle_tab(tab);
                assert!(!panel.open);
            }
        }
        // Read-only smoke test: nothing was edited, so nothing was saved.
        assert!(!dir.file("annotations.json").exists());
        assert_eq!(store, AnnotationStore::default());
    }

    #[test]
    fn renders_populated_lists_long_text_empty_toc_and_out_of_range_pages() {
        let dir = TempDir::new("populated");
        let mut store = store_in(&dir);
        let key = "populated/book.pdf";
        let long_note = format!(
            "{} {} {}",
            "A very long note that keeps going. ".repeat(12),
            "Unicode: کتاب سلام — note.",
            "é".repeat(120)
        );
        assert!(store.set_note(key, 0, &long_note));
        assert!(store.set_note(
            key,
            2,
            "Short note on the third page.\nSecond line\twith   spacing."
        ));
        assert!(store.set_note(key, 3, "Note on the last page."));
        assert!(store.toggle_bookmark(key, 2));
        assert!(store.toggle_bookmark(key, 0));
        assert!(store.toggle_bookmark(key, 3));
        let toc = sample_toc();
        let ctx = egui::Context::default();

        for preset in [
            ThemePreset::Day,
            ThemePreset::Night,
            ThemePreset::LightSepia,
            ThemePreset::DarkSepia,
        ] {
            let colors = ThemeColors::preset(preset);
            let mut panel = DocPanelUi::new();
            for tab in [PanelTab::Contents, PanelTab::Notes, PanelTab::Bookmarks] {
                panel.toggle_tab(tab);
                for _ in 0..2 {
                    let out = frame(&ctx, &mut panel, &mut store, key, &toc, 2, 4, &colors);
                    assert_eq!(out.jump_to, None);
                }
                // Empty table of contents branch.
                if tab == PanelTab::Contents {
                    let out = frame(&ctx, &mut panel, &mut store, key, &[], 2, 4, &colors);
                    assert_eq!(out.jump_to, None);
                }
                // Tiny viewport: content must still lay out without panicking.
                let out = frame_on(
                    &ctx, &mut panel, &mut store, key, &toc, 2, 4, &colors, 260.0, 380.0,
                );
                assert_eq!(out.jump_to, None);
                panel.toggle_tab(tab);
                assert!(!panel.open);
            }
        }

        // Inconsistent page metadata (index past the end, empty document,
        // extreme indices) is clamped for labels/drafts and never panics.
        let mut panel = DocPanelUi::new();
        for tab in [PanelTab::Contents, PanelTab::Notes, PanelTab::Bookmarks] {
            panel.toggle_tab(tab);
            for (page, count) in [
                (999usize, 4usize),
                (4, 4),
                (0, 0),
                (usize::MAX, 0),
                (usize::MAX, usize::MAX),
            ] {
                let out = frame(
                    &ctx,
                    &mut panel,
                    &mut store,
                    key,
                    &toc,
                    page,
                    count,
                    &ThemeColors::preset(ThemePreset::Night),
                );
                assert_eq!(out.jump_to, None);
            }
            panel.toggle_tab(tab);
            assert!(!panel.open);
        }
        // No edits were made by rendering, so the display-only mutations were
        // never written and the original in-memory values remain intact.
        assert_eq!(
            store.note(key, 2),
            "Short note on the third page.\nSecond line\twith   spacing."
        );
        assert_eq!(store.note_count(key), 3);
        assert_eq!(store.bookmarks(key), vec![0, 2, 3]);
        assert!(!dir.file("annotations.json").exists());
    }

    #[test]
    fn draft_loads_from_store_per_page_and_flush_keeps_the_note() {
        let dir = TempDir::new("draft");
        let mut store = store_in(&dir);
        let key = "draft-book";
        assert!(store.set_note(key, 1, "Existing note on page two"));
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::Night);
        let toc = sample_toc();
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        assert!(panel.open);

        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 1, 4, &colors);
        assert_eq!(out.jump_to, None);
        assert_eq!(panel.draft, "Existing note on page two");
        assert!(!panel.dirty);
        panel.flush(&mut store);
        assert_eq!(store.note(key, 1), "Existing note on page two");
        assert!(!panel.dirty);
        assert!(panel.save_error.is_none());

        // Moving to another page loads that page's own (empty) note.
        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 2, 4, &colors);
        assert_eq!(out.jump_to, None);
        assert!(panel.draft.is_empty());
        assert_eq!(store.note(key, 2), "");

        // Coming back reloads the stored note.
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 1, 4, &colors);
        assert_eq!(panel.draft, "Existing note on page two");
        panel.flush(&mut store);

        // reset_for_document clears only draft state; open/active survive.
        panel.reset_for_document();
        assert!(panel.draft.is_empty());
        assert!(!panel.dirty);
        assert!(panel.save_error.is_none());
        assert!(panel.open);
        assert_eq!(panel.active, PanelTab::Notes);
        panel.flush(&mut store);
        assert_eq!(store.note(key, 1), "Existing note on page two");

        // After a reset the panel loads the next document's note. Nothing from
        // the old draft can leak into the new document's key.
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 1, 4, &colors);
        assert_eq!(panel.draft, "Existing note on page two");
        panel.reset_for_document();
        let other = "other-book";
        let _ = frame(&ctx, &mut panel, &mut store, other, &toc, 0, 4, &colors);
        assert!(panel.draft.is_empty());
        assert_eq!(store.note(other, 0), "");
        panel.flush(&mut store);
        assert_eq!(store.note(other, 0), "");
        assert_eq!(store.note(key, 1), "Existing note on page two");

        // Returning to the first document reloads its note from the store.
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 1, 4, &colors);
        assert_eq!(panel.draft, "Existing note on page two");
    }

    #[test]
    fn draft_edits_are_mirrored_then_autosaved_after_the_debounce() {
        let dir = TempDir::new("autosave");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "autosaved-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::Day);
        let toc = sample_toc();
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 3, &colors);
        assert_eq!(out.jump_to, None);
        assert!(panel.draft.is_empty());

        // Simulate the editor's `response.changed()` handler with exact text.
        let exact = "  My note survives exactly.  \nSecond line\n";
        panel.draft = exact.to_owned();
        panel.on_draft_changed(&mut store, key, 0);
        assert_eq!(
            store.note(key, 0),
            exact,
            "edits are mirrored into the store immediately"
        );
        assert!(panel.dirty);
        assert!(panel.last_edit.is_some());
        assert!(panel.mirror.is_some());

        // Debounce: a frame before the quiet period has elapsed does not save.
        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 3, &colors);
        assert_eq!(out.jump_to, None);
        assert!(panel.dirty);
        assert!(
            !path.exists(),
            "autosave must wait for the debounce interval"
        );

        // Simulate the debounce timer elapsing; the next frame writes to disk.
        panel.last_edit = Some(Instant::now() - AUTOSAVE_DELAY - Duration::from_millis(100));
        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 3, &colors);
        assert_eq!(out.jump_to, None);
        assert!(!panel.dirty, "debounced save clears the dirty flag");
        assert!(panel.save_error.is_none());
        assert!(panel.mirror.is_none());
        assert!(path.is_file());
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(
            on_disk.note(key, 0),
            exact,
            "exact user text survives the round trip to disk"
        );
        assert_eq!(on_disk, store);

        // A whitespace-only draft removes the note and autosaves the removal.
        panel.draft = "   \n\t".to_owned();
        panel.on_draft_changed(&mut store, key, 0);
        assert!(panel.dirty);
        assert_eq!(store.note(key, 0), "");
        panel.last_edit = Some(Instant::now() - AUTOSAVE_DELAY - Duration::from_millis(100));
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 3, &colors);
        assert!(!panel.dirty);
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.note(key, 0), "");
        assert!(on_disk.doc(key).is_none());

        // Further typing after a save starts a fresh debounce batch.
        panel.draft = "Second thought".to_owned();
        panel.on_draft_changed(&mut store, key, 0);
        assert!(panel.dirty);
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 3, &colors);
        assert!(panel.dirty, "a new edit restarts the quiet period");
        panel.last_edit = Some(Instant::now() - AUTOSAVE_DELAY - Duration::from_millis(100));
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 3, &colors);
        assert!(!panel.dirty);
        assert_eq!(
            AnnotationStore::load_from(&path).note(key, 0),
            "Second thought"
        );
    }

    #[test]
    fn changing_page_flushes_the_previous_page_and_never_leaks_the_draft() {
        let dir = TempDir::new("pagechange");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "paged-book";
        assert!(store.set_note(key, 1, "Page two's own note"));
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::LightSepia);
        let toc = sample_toc();
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 3, &colors);
        assert!(panel.draft.is_empty());

        panel.draft = "Draft on page one".to_owned();
        panel.on_draft_changed(&mut store, key, 0);
        assert!(panel.dirty);
        assert_eq!(store.note(key, 0), "Draft on page one");
        assert!(!path.exists());

        // Switch page before the debounce fires.
        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 1, 3, &colors);
        assert_eq!(out.jump_to, None);
        assert!(
            !panel.dirty,
            "changing page flushes the pending save of the previous page"
        );
        assert_eq!(
            panel.draft, "Page two's own note",
            "the new page loads its own note into the editor"
        );
        assert_eq!(
            store.note(key, 0),
            "Draft on page one",
            "old draft stayed on its own page"
        );
        assert_eq!(
            store.note(key, 1),
            "Page two's own note",
            "old draft was not written to the new page"
        );
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(
            on_disk.note(key, 0),
            "Draft on page one",
            "previous page was flushed to disk"
        );
        assert_eq!(on_disk.note(key, 1), "Page two's own note");
        assert!(panel.save_error.is_none());

        // Editing page two afterwards leaves page one alone.
        panel.draft = "Edited page two".to_owned();
        panel.on_draft_changed(&mut store, key, 1);
        panel.flush(&mut store);
        assert!(!panel.dirty);
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.note(key, 0), "Draft on page one");
        assert_eq!(on_disk.note(key, 1), "Edited page two");
        assert_eq!(on_disk.note_count(key), 2);

        // Editing and then changing document without an explicit reset never
        // copies the draft into the other document.
        panel.draft = "Only for paged-book".to_owned();
        panel.on_draft_changed(&mut store, key, 1);
        let _ = frame(
            &ctx,
            &mut panel,
            &mut store,
            "another-book",
            &toc,
            1,
            3,
            &colors,
        );
        assert_eq!(panel.draft, "");
        assert_eq!(store.note("another-book", 1), "");
        assert_eq!(store.note(key, 1), "Only for paged-book");
        assert_eq!(
            AnnotationStore::load_from(&path).note(key, 1),
            "Only for paged-book"
        );
    }

    #[test]
    fn closing_from_the_top_bar_toggle_flushes_the_pending_draft() {
        let dir = TempDir::new("toggleflush");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "toggle-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::DarkSepia);
        let toc = sample_toc();
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 2, &colors);

        panel.draft = "typed just before closing".to_owned();
        panel.on_draft_changed(&mut store, key, 0);
        assert!(panel.dirty && panel.mirror.is_some());
        assert!(!path.exists());

        // Closing the active tab through the top-bar toggle has no store
        // handle; it flushes through the mirrored snapshot instead.
        panel.toggle_tab(PanelTab::Notes);
        assert!(!panel.open);
        assert!(!panel.dirty);
        assert!(panel.save_error.is_none());
        assert!(panel.mirror.is_none());
        assert!(path.is_file());
        assert_eq!(
            AnnotationStore::load_from(&path).note(key, 0),
            "typed just before closing"
        );

        // The closed panel draws nothing, returns no jump and keeps the draft.
        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 2, &colors);
        assert_eq!(out.jump_to, None);
        assert!(!panel.open);
        assert_eq!(panel.draft, "typed just before closing");

        // Reopening keeps the same draft and store contents.
        panel.toggle_tab(PanelTab::Notes);
        assert!(panel.open);
        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 2, &colors);
        assert_eq!(out.jump_to, None);
        assert_eq!(panel.draft, "typed just before closing");
        assert_eq!(store.note(key, 0), "typed just before closing");
        assert!(!panel.dirty);

        // Closing and immediately flushing again is a harmless no-op.
        panel.flush(&mut store);
        assert!(!panel.dirty);
        assert_eq!(
            AnnotationStore::load_from(&path).note(key, 0),
            "typed just before closing"
        );
    }

    #[test]
    fn save_failure_is_reported_kept_dirty_and_can_recover() {
        let dir = TempDir::new("errors");
        // A directory at the store's path makes every save fail.
        let blocked = dir.file("blocked");
        fs::create_dir_all(&blocked).unwrap();
        let mut store = AnnotationStore::load_from(&blocked);
        let key = "blocked-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::Night);
        let toc = sample_toc();
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 2, &colors);

        panel.draft = "must not be lost".to_owned();
        panel.on_draft_changed(&mut store, key, 0);
        // Let the debounce elapse; the save attempt fails.
        panel.last_edit = Some(Instant::now() - AUTOSAVE_DELAY - Duration::from_millis(100));
        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 2, &colors);
        assert_eq!(out.jump_to, None);
        assert!(panel.dirty, "a failed save stays dirty for retry");
        assert!(
            panel.save_error.is_some(),
            "the failure is surfaced for the UI"
        );
        assert!(
            panel.mirror.is_some(),
            "the mirrored snapshot is refreshed on failure"
        );
        assert_eq!(
            store.note(key, 0),
            "must not be lost",
            "the edit stays in memory"
        );
        assert_eq!(panel.draft, "must not be lost");

        // Further frames still render and keep reporting the error.
        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 2, &colors);
        assert_eq!(out.jump_to, None);
        assert!(panel.save_error.is_some());
        assert!(panel.dirty);
        assert_eq!(panel.draft, "must not be lost");

        // flush() also reports through state instead of panicking.
        panel.flush(&mut store);
        assert!(panel.dirty);
        assert!(panel.save_error.is_some());
        assert_eq!(store.note(key, 0), "must not be lost");

        // Bookmark and list actions reuse the same error path.
        assert!(panel.toggle_current_bookmark(&mut store, key, 0));
        assert!(panel.dirty);
        assert!(panel.save_error.is_some());
        assert!(store.is_bookmarked(key, 0));

        // Once the destination can be written again, the next flush saves the
        // draft and the bookmark in one go and clears the error state.
        fs::remove_dir_all(&blocked).unwrap();
        panel.flush(&mut store);
        assert!(!panel.dirty, "a successful retry clears the pending state");
        assert!(panel.save_error.is_none());
        assert!(panel.mirror.is_none());
        assert!(blocked.is_file(), "the retry wrote the annotations file");
        let on_disk = AnnotationStore::load_from(&blocked);
        assert_eq!(on_disk.note(key, 0), "must not be lost");
        assert_eq!(on_disk.bookmarks(key), vec![0]);
        assert_eq!(on_disk, store);
    }

    #[test]
    fn clean_panel_follows_store_changes_but_never_clobbers_a_pending_draft() {
        let dir = TempDir::new("resync");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "resync-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::Day);
        let toc = sample_toc();
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 2, &colors);
        assert!(panel.draft.is_empty());
        assert!(!panel.dirty);

        // Someone seeds the store while the panel is closed and clean: the
        // next frame shows the stored note instead of a stale empty draft.
        assert!(store.set_note(key, 0, "Seeded outside the editor"));
        assert!(store.save().is_ok());
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 2, &colors);
        assert_eq!(panel.draft, "Seeded outside the editor");
        assert!(!panel.dirty);

        // A local unsaved draft always wins over the store copy.
        panel.draft = "Local edit in progress".to_owned();
        panel.on_draft_changed(&mut store, key, 0);
        assert!(panel.dirty);
        assert!(store.set_note(key, 0, "Changed behind our back"));
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 0, 2, &colors);
        assert_eq!(
            panel.draft, "Local edit in progress",
            "a pending draft is never overwritten"
        );
        assert_eq!(store.note(key, 0), "Local edit in progress");
        panel.flush(&mut store);
        assert_eq!(
            AnnotationStore::load_from(&path).note(key, 0),
            "Local edit in progress"
        );

        // Typing only spaces into an empty page is not treated as stale.
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 1, 2, &colors);
        assert!(panel.draft.is_empty());
        panel.draft = "   ".to_owned();
        panel.on_draft_changed(&mut store, key, 1);
        assert!(
            !panel.dirty,
            "typing only spaces does not create a stored note or a pending save"
        );
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 1, 2, &colors);
        assert_eq!(
            panel.draft, "   ",
            "whitespace being typed is not erased by a clean resync"
        );
        assert_eq!(store.note(key, 1), "");
    }

    #[test]
    fn bookmark_and_delete_actions_save_immediately() {
        let dir = TempDir::new("actions");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "actions-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::Night);
        let toc = sample_toc();
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Bookmarks);
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 2, 5, &colors);
        assert!(!store.is_bookmarked(key, 2));

        // Toggle on, then off, each saved immediately.
        assert!(panel.toggle_current_bookmark(&mut store, key, 2));
        assert!(store.is_bookmarked(key, 2));
        assert!(!panel.dirty);
        assert!(panel.save_error.is_none());
        assert_eq!(AnnotationStore::load_from(&path).bookmarks(key), vec![2]);
        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 2, 5, &colors);
        assert_eq!(out.jump_to, None);
        assert!(!panel.toggle_current_bookmark(&mut store, key, 2));
        assert!(!store.is_bookmarked(key, 2));
        assert!(store.bookmarks(key).is_empty());
        assert_eq!(
            AnnotationStore::load_from(&path).bookmarks(key),
            Vec::<usize>::new()
        );

        // Bookmarks on other pages, then remove one through the list action.
        store.set_bookmark(key, 0, true);
        store.set_bookmark(key, 4, true);
        store.save().expect("seed bookmarks");
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 2, 5, &colors);
        panel.remove_bookmark_on_page(&mut store, key, 4);
        assert_eq!(store.bookmarks(key), vec![0]);
        assert_eq!(AnnotationStore::load_from(&path).bookmarks(key), vec![0]);
        assert!(!panel.dirty);

        // Notes: attach two, then delete the current page's note.
        assert!(store.set_note(key, 2, "current page note"));
        assert!(store.set_note(key, 0, "first page note"));
        store.save().expect("seed notes");
        panel.toggle_tab(PanelTab::Bookmarks); // closes bookmarks, nothing pending
        panel.toggle_tab(PanelTab::Notes);
        assert!(panel.open);
        assert_eq!(panel.active, PanelTab::Notes);
        let _ = frame(&ctx, &mut panel, &mut store, key, &toc, 2, 5, &colors);
        assert_eq!(panel.draft, "current page note");

        panel.remove_note(&mut store, key, 2, 2);
        assert_eq!(store.note(key, 2), "");
        assert!(
            panel.draft.is_empty(),
            "deleting the current page's note clears the editor draft"
        );
        assert!(!panel.dirty);
        assert!(panel.save_error.is_none());
        assert_eq!(
            AnnotationStore::load_from(&path).notes(key),
            vec![(0, "first page note".to_string())]
        );

        // Removing another page's note keeps the live draft (and saves it too).
        panel.draft = "Keep editing page three".to_owned();
        panel.on_draft_changed(&mut store, key, 2);
        panel.remove_note(&mut store, key, 2, 0);
        assert_eq!(panel.draft, "Keep editing page three");
        assert_eq!(
            AnnotationStore::load_from(&path).notes(key),
            vec![(2, "Keep editing page three".to_string())]
        );
        assert!(!panel.dirty);

        // Deleting a page that has no stored note is a harmless no-op.
        panel.remove_note(&mut store, key, 2, 1);
        assert_eq!(panel.draft, "Keep editing page three");
        assert_eq!(store.note(key, 2), "Keep editing page three");
        assert!(!panel.dirty);
        let out = frame(&ctx, &mut panel, &mut store, key, &toc, 2, 5, &colors);
        assert_eq!(out.jump_to, None);
        assert_eq!(panel.draft, "Keep editing page three");
    }

    #[test]
    fn preview_text_collapses_whitespace_and_truncates_by_chars() {
        assert_eq!(preview_text("  hello \n\t world  ", 80), "hello world");
        assert_eq!(preview_text("", 80), "");
        assert_eq!(preview_text("   \n\t ", 80), "");
        let exact_80 = "a".repeat(80);
        assert_eq!(
            preview_text(&exact_80, 80),
            exact_80,
            "text at the limit is not truncated"
        );
        let long_ascii = format!("{}  \n  {}", "x".repeat(70), "y".repeat(30));
        let preview = preview_text(&long_ascii, 80);
        assert_eq!(preview.chars().count(), 80);
        assert!(preview.ends_with('…'));
        assert!(!preview.contains('\n'));
        assert!(preview.starts_with(&"x".repeat(70)));
        // Non-ASCII text is counted and cut by Unicode scalar values.
        let unicode = "کتاب سلام ".repeat(30);
        let preview = preview_text(&unicode, 80);
        assert_eq!(preview.chars().count(), 80);
        assert!(preview.ends_with('…'));
        assert!(preview.starts_with("کتاب سلام"));
        assert_eq!(preview_text("anything", 0), "");
        assert_eq!(preview_text("abc", 3), "abc");
        assert_eq!(preview_text("abcd", 3), "ab…");
    }

    #[test]
    fn palettes_keep_text_contrast_readable_on_all_bundled_themes() {
        fn channel(c: u8) -> f32 {
            let s = c as f32 / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        fn relative_luminance(c: egui::Color32) -> f32 {
            0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
        }
        fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
            let (la, lb) = (relative_luminance(a), relative_luminance(b));
            (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
        }
        for preset in [
            ThemePreset::Day,
            ThemePreset::Night,
            ThemePreset::LightSepia,
            ThemePreset::DarkSepia,
        ] {
            let p = ThemePalette::from_theme(&ThemeColors::preset(preset));
            assert!(
                contrast(p.text, p.chrome) >= 7.0,
                "{preset:?} body text on chrome: {}",
                contrast(p.text, p.chrome)
            );
            assert!(
                contrast(p.text, p.card) >= 7.0,
                "{preset:?} body text on card: {}",
                contrast(p.text, p.card)
            );
            assert!(
                contrast(p.muted, p.chrome) >= 4.5,
                "{preset:?} muted text on chrome: {}",
                contrast(p.muted, p.chrome)
            );
            assert!(
                contrast(p.muted, p.card) >= 4.5,
                "{preset:?} muted text on card: {}",
                contrast(p.muted, p.card)
            );
            assert!(
                contrast(p.accent_text, p.tint) >= 4.5,
                "{preset:?} accent text on tint: {}",
                contrast(p.accent_text, p.tint)
            );
            assert!(
                contrast(p.accent_text, p.card) >= 4.5,
                "{preset:?} accent text on card: {}",
                contrast(p.accent_text, p.card)
            );
            assert!(
                contrast(p.on_accent, p.accent) >= 4.5,
                "{preset:?} active tab label on accent: {}",
                contrast(p.on_accent, p.accent)
            );
            assert!(
                contrast(p.error, p.chrome) >= 4.5,
                "{preset:?} error text on chrome: {}",
                contrast(p.error, p.chrome)
            );
            // Every theme picks the expected side for active-tab text.
            if luma(ThemeColors::preset(preset).accent) > 0.55 {
                assert!(
                    relative_luminance(p.on_accent) < 0.1,
                    "{preset:?} should use dark text on a light accent"
                );
            } else {
                assert!(
                    relative_luminance(p.on_accent) > 0.7,
                    "{preset:?} should use light text on a dark accent"
                );
            }
        }
    }

    #[test]
    fn note_edits_attach_refresh_and_remove_the_saved_context() {
        let dir = TempDir::new("note-context");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "context-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::Night);
        let toc = sample_toc();
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        let first = sans_context();
        let second = bookmark_context();

        // Merely viewing an empty page stores nothing and returns no jump.
        let out = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 1, 4, &colors, &first,
        );
        assert_eq!(out, DocPanelOutput::default());
        assert!(panel.draft.is_empty());
        assert!(!panel.dirty);
        assert!(store.doc(key).is_none());
        assert!(!path.exists());

        // Typing a new note attaches the current typography + anchor
        // immediately, both in the store and in the autosave mirror.
        panel.draft = "Remember this passage".to_owned();
        panel.on_draft_changed(&mut store, key, 1);
        assert!(panel.dirty);
        assert_eq!(store.note(key, 1), "Remember this passage");
        assert_eq!(store.note_context(key, 1), Some(&first));
        assert_eq!(
            panel
                .mirror
                .as_ref()
                .and_then(|mirror| mirror.note_context(key, 1)),
            Some(&first),
            "autosave mirror carries the context"
        );
        assert!(!path.exists(), "the write is still debounced");

        // Debounce elapses: text and context are written to disk together.
        panel.last_edit = Some(Instant::now() - AUTOSAVE_DELAY - Duration::from_millis(100));
        let out = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 1, 4, &colors, &first,
        );
        assert_eq!(out, DocPanelOutput::default());
        assert!(!panel.dirty);
        assert!(panel.mirror.is_none());
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.note(key, 1), "Remember this passage");
        assert_eq!(on_disk.note_context(key, 1), Some(&first));
        assert_eq!(on_disk, store);

        // Merely viewing/flushing the note under other settings never rewrites
        // the context it was saved with.
        let clean = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 1, 4, &colors, &second,
        );
        assert_eq!(clean, DocPanelOutput::default());
        assert!(!panel.dirty);
        assert_eq!(
            panel.mark_context, second,
            "the panel tracks the latest current context"
        );
        panel.flush(&mut store);
        assert!(!panel.dirty);
        assert_eq!(
            store.note_context(key, 1),
            Some(&first),
            "flush of an untouched note keeps its saved context"
        );
        assert_eq!(
            AnnotationStore::load_from(&path).note_context(key, 1),
            Some(&first)
        );

        // A real edit refreshes the context to the settings under which the
        // edit is made, and the refreshed context reaches the autosave mirror,
        // the store and finally the file.
        panel.draft = "Remember this passage, edited under new type".to_owned();
        panel.on_draft_changed(&mut store, key, 1);
        assert!(panel.dirty);
        assert_eq!(store.note_context(key, 1), Some(&second));
        assert_eq!(
            panel
                .mirror
                .as_ref()
                .and_then(|mirror| mirror.note_context(key, 1)),
            Some(&second)
        );
        panel.last_edit = Some(Instant::now() - AUTOSAVE_DELAY - Duration::from_millis(100));
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 1, 4, &colors, &second,
        );
        assert!(!panel.dirty);
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(
            on_disk.note(key, 1),
            "Remember this passage, edited under new type"
        );
        assert_eq!(on_disk.note_context(key, 1), Some(&second));
        assert_eq!(on_disk, store);

        // Clearing the editor removes the note AND its context everywhere.
        panel.draft = "   \n\t ".to_owned();
        panel.on_draft_changed(&mut store, key, 1);
        assert!(panel.dirty);
        assert_eq!(store.note(key, 1), "");
        assert!(store.note_context(key, 1).is_none());
        assert_eq!(
            panel
                .mirror
                .as_ref()
                .and_then(|mirror| mirror.note_context(key, 1)),
            None
        );
        panel.last_edit = Some(Instant::now() - AUTOSAVE_DELAY - Duration::from_millis(100));
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 1, 4, &colors, &second,
        );
        assert!(!panel.dirty);
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.note(key, 1), "");
        assert!(on_disk.note_context(key, 1).is_none());
        assert!(
            on_disk.doc(key).is_none(),
            "the note and its context were the document's only content"
        );
    }

    #[test]
    fn flush_attaches_context_only_to_notes_whose_text_changed() {
        let dir = TempDir::new("flush-context");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "flush-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::Day);
        let toc = sample_toc();
        let current = sans_context();

        // A legacy note (no saved context) that is only opened and flushed
        // stays legacy; nothing is saved because nothing changed.
        assert!(store.set_note(key, 1, "Legacy note"));
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 1, 4, &colors, &current,
        );
        assert_eq!(panel.draft, "Legacy note");
        panel.flush(&mut store);
        assert!(!panel.dirty);
        assert!(
            store.note_context(key, 1).is_none(),
            "flushing an untouched legacy note must not bind it to current settings"
        );
        assert!(!path.exists(), "nothing changed, so nothing was saved");

        // The same holds for a note saved under different typography.
        let old = other_context();
        assert!(store.set_note_with_context(key, 2, "Styled note", &old));
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 2, 4, &colors, &current,
        );
        assert_eq!(panel.draft, "Styled note");
        panel.flush(&mut store);
        assert_eq!(store.note_context(key, 2), Some(&old));
        assert!(!path.exists());

        // A changed draft that was not mirrored through on_draft_changed is
        // committed by flush together with the current context.
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 3, 4, &colors, &current,
        );
        assert_eq!(panel.draft, "");
        panel.draft = "Typed without the change hook".to_owned();
        panel.flush(&mut store);
        assert!(!panel.dirty);
        assert_eq!(store.note(key, 3), "Typed without the change hook");
        assert_eq!(store.note_context(key, 3), Some(&current));
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.note(key, 3), "Typed without the change hook");
        assert_eq!(on_disk.note_context(key, 3), Some(&current));
        assert!(on_disk.note_context(key, 1).is_none());
        assert_eq!(on_disk.note_context(key, 2), Some(&old));
        assert_eq!(on_disk, store);

        // Flushing the legacy note again after its context was saved never
        // attaches the current context retroactively.
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 2, 4, &colors, &current,
        );
        panel.flush(&mut store);
        assert_eq!(store.note_context(key, 2), Some(&old));
    }

    #[test]
    fn pending_draft_resync_restores_its_context_if_the_store_changed_behind_its_back() {
        let dir = TempDir::new("resync-context");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "resync-context-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::LightSepia);
        let toc = sample_toc();
        let current = sans_context();
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 1, 3, &colors, &current,
        );
        panel.draft = "Local edit in progress".to_owned();
        panel.on_draft_changed(&mut store, key, 1);
        assert!(panel.dirty);
        assert_eq!(store.note_context(key, 1), Some(&current));

        // Something else removes the note (and therefore its context) while
        // the local draft is still pending.
        assert!(store.set_note(key, 1, ""));
        assert!(store.note_context(key, 1).is_none());

        // The pending draft wins and is mirrored back with its context.
        panel.last_edit = Some(Instant::now());
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 1, 3, &colors, &current,
        );
        assert!(panel.dirty);
        assert_eq!(panel.draft, "Local edit in progress");
        assert_eq!(store.note(key, 1), "Local edit in progress");
        assert_eq!(store.note_context(key, 1), Some(&current));
        panel.flush(&mut store);
        assert!(!panel.dirty);
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.note(key, 1), "Local edit in progress");
        assert_eq!(on_disk.note_context(key, 1), Some(&current));
    }

    #[test]
    fn store_less_close_persists_the_attached_context_through_the_mirror() {
        let dir = TempDir::new("toggle-context");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "toggle-context-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::DarkSepia);
        let toc = sample_toc();
        let current = sans_context();
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 0, 2, &colors, &current,
        );

        panel.draft = "typed then closed from the top bar".to_owned();
        panel.on_draft_changed(&mut store, key, 0);
        assert!(panel.dirty && panel.mirror.is_some());
        assert_eq!(
            panel
                .mirror
                .as_ref()
                .and_then(|mirror| mirror.note_context(key, 0)),
            Some(&current)
        );
        assert!(!path.exists(), "still inside the autosave debounce");

        // Closing the active tab from the top bar has no store handle; the
        // mirrored snapshot carries the attached context to disk.
        panel.toggle_tab(PanelTab::Notes);
        assert!(!panel.open);
        assert!(!panel.dirty);
        assert!(panel.mirror.is_none());
        assert!(panel.save_error.is_none());
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.note(key, 0), "typed then closed from the top bar");
        assert_eq!(on_disk.note_context(key, 0), Some(&current));
        assert_eq!(on_disk, store);

        // Reopening under different settings and flushing the untouched note
        // keeps the context captured when the note was edited.
        let next = other_context();
        panel.toggle_tab(PanelTab::Notes);
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 0, 2, &colors, &next,
        );
        assert_eq!(panel.draft, "typed then closed from the top bar");
        panel.flush(&mut store);
        assert!(!panel.dirty);
        assert_eq!(store.note_context(key, 0), Some(&current));
        assert_eq!(
            AnnotationStore::load_from(&path).note_context(key, 0),
            Some(&current)
        );
    }

    #[test]
    fn panel_bookmark_toggle_attaches_current_context_and_removal_clears_it() {
        let dir = TempDir::new("bookmark-context");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "bookmarked-context-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::DarkSepia);
        let toc = sample_toc();
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Bookmarks);
        let current = bookmark_context();

        // Render the Bookmarks tab on page 2 under the current typography/anchor.
        let out = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 2, 5, &colors, &current,
        );
        assert_eq!(out, DocPanelOutput::default());
        assert!(!store.is_bookmarked(key, 2));
        assert!(!panel.dirty);
        assert!(!path.exists());

        // Adding through the panel's toggle stores the bookmark with the
        // context and saves immediately.
        assert!(panel.toggle_current_bookmark(&mut store, key, 2));
        assert!(store.is_bookmarked(key, 2));
        assert_eq!(store.bookmark_context(key, 2), Some(&current));
        assert!(!panel.dirty);
        assert!(panel.save_error.is_none());
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.bookmarks(key), vec![2]);
        assert_eq!(on_disk.bookmark_context(key, 2), Some(&current));

        // Re-rendering under another context does not rewrite the saved context.
        let other = sans_context();
        let out = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 2, 5, &colors, &other,
        );
        assert_eq!(out, DocPanelOutput::default());
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 2, 5, &colors, &other,
        );
        assert_eq!(store.bookmark_context(key, 2), Some(&current));

        // Toggling off removes the bookmark together with its context.
        assert!(!panel.toggle_current_bookmark(&mut store, key, 2));
        assert!(!store.is_bookmarked(key, 2));
        assert!(store.bookmark_context(key, 2).is_none());
        assert!(store.doc(key).is_none());
        let on_disk = AnnotationStore::load_from(&path);
        assert!(on_disk.bookmarks(key).is_empty());
        assert!(on_disk.bookmark_context(key, 2).is_none());
        assert!(on_disk.doc(key).is_none());

        // Bookmark 0 with a context and bookmark 4 without one; removing page
        // 0 through the list action clears only that bookmark's context.
        assert!(store.toggle_bookmark_with_context(key, 0, &current));
        store.set_bookmark(key, 4, true);
        store.save().expect("seed bookmarks");
        let _ = frame_with_context(
            &ctx, &mut panel, &mut store, key, &toc, 2, 5, &colors, &other,
        );
        panel.remove_bookmark_on_page(&mut store, key, 0);
        assert_eq!(store.bookmarks(key), vec![4]);
        assert!(store.bookmark_context(key, 0).is_none());
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.bookmarks(key), vec![4]);
        assert!(on_disk.bookmark_context(key, 0).is_none());
        assert!(!panel.dirty);

        // With an empty (default) context the panel still adds a plain
        // bookmark and never invents a context for it.
        let mut plain_panel = DocPanelUi::new();
        plain_panel.toggle_tab(PanelTab::Bookmarks);
        let _ = frame_with_context(
            &ctx,
            &mut plain_panel,
            &mut store,
            key,
            &toc,
            3,
            5,
            &colors,
            &MarkContext::default(),
        );
        assert!(plain_panel.toggle_current_bookmark(&mut store, key, 3));
        assert!(store.is_bookmarked(key, 3));
        assert!(store.bookmark_context(key, 3).is_none());
        assert_eq!(store.bookmarks(key), vec![3, 4]);
        let on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.bookmarks(key), vec![3, 4]);
        assert!(on_disk.bookmark_context(key, 3).is_none());
        assert!(on_disk.bookmark_context(key, 4).is_none());
    }

    #[test]
    fn panel_delete_note_clears_its_context_and_keeps_other_marks_contexts() {
        let dir = TempDir::new("delete-context");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "deleted-context-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::Night);
        let toc = sample_toc();
        let note_one = sans_context();
        let note_three = other_context();
        let bookmark_one = bookmark_context();
        assert!(store.set_note_with_context(key, 1, "Page two note", &note_one));
        assert!(store.set_note_with_context(key, 3, "Page four note", &note_three));
        assert!(store.add_bookmark_with_context(key, 1, &bookmark_one));
        store.save().expect("seed annotations");

        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        let _ = frame_with_context(
            &ctx,
            &mut panel,
            &mut store,
            key,
            &toc,
            1,
            5,
            &colors,
            &note_three,
        );
        assert_eq!(panel.draft, "Page two note");

        // Deleting the note on the page being edited clears the editor draft,
        // the note and its context; the bookmark on the same page keeps its
        // own context and the note on page 3 keeps its context too.
        panel.remove_note(&mut store, key, 1, 1);
        assert_eq!(store.note(key, 1), "");
        assert!(store.note_context(key, 1).is_none());
        assert!(panel.draft.is_empty());
        assert!(!panel.dirty);
        assert_eq!(store.note(key, 3), "Page four note");
        assert_eq!(store.note_context(key, 3), Some(&note_three));
        assert_eq!(store.bookmark_context(key, 1), Some(&bookmark_one));
        let mut on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.note(key, 1), "");
        assert!(on_disk.note_context(key, 1).is_none());
        assert_eq!(on_disk.note_context(key, 3), Some(&note_three));
        assert_eq!(on_disk.bookmark_context(key, 1), Some(&bookmark_one));

        // Deleting another page's note clears that note's context as well.
        panel.remove_note(&mut store, key, 1, 3);
        assert_eq!(store.note(key, 3), "");
        assert!(store.note_context(key, 3).is_none());
        assert_eq!(store.bookmark_context(key, 1), Some(&bookmark_one));
        on_disk = AnnotationStore::load_from(&path);
        assert_eq!(on_disk.notes(key), Vec::<(usize, String)>::new());
        assert!(on_disk
            .doc(key)
            .expect("bookmark keeps document alive")
            .note_contexts
            .is_empty());
        assert_eq!(on_disk.bookmark_context(key, 1), Some(&bookmark_one));

        // Deleting a page with no note is a no-op and leaves everything intact.
        panel.remove_note(&mut store, key, 1, 2);
        assert_eq!(store.bookmark_context(key, 1), Some(&bookmark_one));
        assert!(!panel.dirty);
    }

    #[test]
    fn jump_payloads_carry_each_marks_own_saved_context_and_keep_jump_to() {
        let mut store = AnnotationStore::default();
        let key = "jumpy";
        let note_full = sans_context();
        let note_anchor_only = MarkContext::new(None, Some("anchor-only:note".into()));
        let bookmark_full = bookmark_context();
        let bookmark_typography_only = MarkContext::new(Some(SavedTypography::default()), None);

        // Page 0: styled note + legacy bookmark. Page 2: legacy note + styled
        // bookmark. Page 4: anchor-only note + typography-only bookmark.
        assert!(store.set_note_with_context(key, 0, "Styled note", &note_full));
        store.set_bookmark(key, 0, true);
        assert!(store.set_note(key, 2, "Legacy note"));
        assert!(store.add_bookmark_with_context(key, 2, &bookmark_full));
        assert!(store.set_note_with_context(key, 4, "Anchor-only note", &note_anchor_only));
        assert!(store.add_bookmark_with_context(key, 4, &bookmark_typography_only));
        let before = store.clone();

        // A click on the styled note carries its typography and anchor.
        let mut styled_note = DocPanelOutput::default();
        styled_note.jump_to_mark(&store, key, JumpKind::Note, 0);
        assert_eq!(styled_note.jump_to, Some(0));
        assert_eq!(
            styled_note.jump,
            Some(DocJump {
                page: 0,
                kind: JumpKind::Note,
                typography: note_full.typography.clone(),
                anchor: note_full.anchor.clone()
            })
        );

        // Legacy note and legacy bookmark still jump by page, without context.
        let mut legacy_note = DocPanelOutput::default();
        legacy_note.jump_to_mark(&store, key, JumpKind::Note, 2);
        assert_eq!(legacy_note.jump_to, Some(2));
        assert_eq!(
            legacy_note.jump,
            Some(DocJump {
                page: 2,
                kind: JumpKind::Note,
                typography: None,
                anchor: None
            })
        );
        let mut legacy_bookmark = DocPanelOutput::default();
        legacy_bookmark.jump_to_mark(&store, key, JumpKind::Bookmark, 0);
        assert_eq!(legacy_bookmark.jump_to, Some(0));
        assert_eq!(
            legacy_bookmark.jump,
            Some(DocJump {
                page: 0,
                kind: JumpKind::Bookmark,
                typography: None,
                anchor: None
            })
        );

        // A bookmark carries the bookmark's own context even when the same
        // page also has a note with a different context.
        let mut styled_bookmark = DocPanelOutput::default();
        styled_bookmark.jump_to_mark(&store, key, JumpKind::Bookmark, 2);
        assert_eq!(styled_bookmark.jump_to, Some(2));
        assert_eq!(
            styled_bookmark.jump,
            Some(DocJump {
                page: 2,
                kind: JumpKind::Bookmark,
                typography: bookmark_full.typography.clone(),
                anchor: bookmark_full.anchor.clone()
            })
        );
        let mut note_on_same_page = DocPanelOutput::default();
        note_on_same_page.jump_to_mark(&store, key, JumpKind::Note, 2);
        assert_eq!(note_on_same_page.jump_to, Some(2));
        assert_eq!(
            note_on_same_page.jump,
            Some(DocJump {
                page: 2,
                kind: JumpKind::Note,
                typography: None,
                anchor: None
            })
        );

        // Contexts that carry only one part come back with only that part.
        let mut anchor_only = DocPanelOutput::default();
        anchor_only.jump_to_mark(&store, key, JumpKind::Note, 4);
        assert_eq!(anchor_only.jump_to, Some(4));
        assert_eq!(
            anchor_only.jump,
            Some(DocJump {
                page: 4,
                kind: JumpKind::Note,
                typography: None,
                anchor: Some("anchor-only:note".into())
            })
        );
        let mut typography_only = DocPanelOutput::default();
        typography_only.jump_to_mark(&store, key, JumpKind::Bookmark, 4);
        assert_eq!(typography_only.jump_to, Some(4));
        assert_eq!(
            typography_only.jump,
            Some(DocJump {
                page: 4,
                kind: JumpKind::Bookmark,
                typography: Some(SavedTypography::default()),
                anchor: None
            })
        );

        // Pages without the requested mark fall back to a plain page jump.
        let mut missing_note = DocPanelOutput::default();
        missing_note.jump_to_mark(&store, key, JumpKind::Note, 9);
        assert_eq!(missing_note.jump_to, Some(9));
        assert_eq!(
            missing_note.jump,
            Some(DocJump {
                page: 9,
                kind: JumpKind::Note,
                typography: None,
                anchor: None
            })
        );
        let mut missing_bookmark = DocPanelOutput::default();
        missing_bookmark.jump_to_mark(&store, key, JumpKind::Bookmark, 9);
        assert_eq!(missing_bookmark.jump_to, Some(9));
        assert_eq!(
            missing_bookmark.jump,
            Some(DocJump {
                page: 9,
                kind: JumpKind::Bookmark,
                typography: None,
                anchor: None
            })
        );

        // Contents jumps carry no context but populate both fields consistently.
        let mut contents = DocPanelOutput::default();
        contents.jump_to_contents(3);
        assert_eq!(contents.jump_to, Some(3));
        assert_eq!(
            contents.jump,
            Some(DocJump {
                page: 3,
                kind: JumpKind::Contents,
                typography: None,
                anchor: None
            })
        );

        // Building outputs never mutates the store.
        assert_eq!(store, before);
        assert_eq!(store.note_context(key, 2), None);
        assert_eq!(store.bookmark_context(key, 2), Some(&bookmark_full));
        assert_eq!(store.note_context(key, 4), Some(&note_anchor_only));
    }

    #[test]
    fn clicking_rows_in_the_rendered_panel_returns_note_and_bookmark_contexts() {
        let dir = TempDir::new("click-context");
        let path = dir.file("annotations.json");
        let mut store = store_in(&dir);
        let key = "clickable-context-book";
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(ThemePreset::Night);
        let toc = sample_toc();
        let note_ctx = sans_context();
        let bookmark_ctx = bookmark_context();
        let current = other_context();
        // Page 0: styled note + legacy bookmark. Page 2: legacy note + styled bookmark.
        assert!(store.set_note_with_context(key, 0, "Styled note on the first page", &note_ctx));
        store.set_bookmark(key, 0, true);
        assert!(store.set_note(key, 2, "Legacy note on the third page"));
        assert!(store.add_bookmark_with_context(key, 2, &bookmark_ctx));
        store.save().expect("seed annotations");
        let before = store.clone();

        // Notes tab, viewed on page 2 under an unrelated current context.
        // Clicking the "Page 1" link of the styled note returns its saved context.
        let mut panel = DocPanelUi::new();
        panel.toggle_tab(PanelTab::Notes);
        let out = click_visible_text(
            &ctx, &mut panel, &mut store, key, &toc, 2, 4, &colors, &current, "Page 1",
        );
        assert_eq!(out.jump_to, Some(0));
        assert_eq!(
            out.jump,
            Some(DocJump {
                page: 0,
                kind: JumpKind::Note,
                typography: note_ctx.typography.clone(),
                anchor: note_ctx.anchor.clone()
            })
        );

        // Clicking the legacy note's "Page 3" link still jumps by page, with no context.
        let out = click_visible_text(
            &ctx, &mut panel, &mut store, key, &toc, 2, 4, &colors, &current, "Page 3",
        );
        assert_eq!(out.jump_to, Some(2));
        assert_eq!(
            out.jump,
            Some(DocJump {
                page: 2,
                kind: JumpKind::Note,
                typography: None,
                anchor: None
            })
        );

        // Clicking a note's preview text (not just its page link) returns the note context.
        let out = click_visible_text(
            &ctx,
            &mut panel,
            &mut store,
            key,
            &toc,
            2,
            4,
            &colors,
            &current,
            "Styled note on the first page",
        );
        assert_eq!(out.jump_to, Some(0));
        assert_eq!(
            out.jump,
            Some(DocJump {
                page: 0,
                kind: JumpKind::Note,
                typography: note_ctx.typography.clone(),
                anchor: note_ctx.anchor.clone()
            })
        );

        // Bookmarks tab on page 2: the styled bookmark row ("Page 3" is the
        // lowest such label; the header "Page 3" sits above it) returns the
        // bookmark's own saved context.
        panel.toggle_tab(PanelTab::Bookmarks);
        let out = click_visible_text(
            &ctx, &mut panel, &mut store, key, &toc, 2, 4, &colors, &current, "Page 3",
        );
        assert_eq!(out.jump_to, Some(2));
        assert_eq!(
            out.jump,
            Some(DocJump {
                page: 2,
                kind: JumpKind::Bookmark,
                typography: bookmark_ctx.typography.clone(),
                anchor: bookmark_ctx.anchor.clone()
            })
        );

        // The legacy bookmark for page 0 jumps by page with no context.
        let out = click_visible_text(
            &ctx, &mut panel, &mut store, key, &toc, 2, 4, &colors, &current, "Page 1",
        );
        assert_eq!(out.jump_to, Some(0));
        assert_eq!(
            out.jump,
            Some(DocJump {
                page: 0,
                kind: JumpKind::Bookmark,
                typography: None,
                anchor: None
            })
        );

        // Contents rows keep working: jump_to is populated and jump says Contents.
        panel.toggle_tab(PanelTab::Contents);
        let out = click_visible_text(
            &ctx,
            &mut panel,
            &mut store,
            key,
            &toc,
            2,
            4,
            &colors,
            &current,
            "Subsection 1.1",
        );
        // (`sample_toc` gives "Subsection 1.1" page 1, depth 2.)
        assert_eq!(out.jump_to, Some(1));
        assert_eq!(
            out.jump,
            Some(DocJump {
                page: 1,
                kind: JumpKind::Contents,
                typography: None,
                anchor: None
            })
        );

        // None of this clicking edited or persisted anything.
        assert_eq!(store, before);
        assert_eq!(AnnotationStore::load_from(&path), before);
        assert!(!panel.dirty);
    }
}
