//! Per-document page notes and page bookmarks.
//!
//! Annotations deliberately live in their own JSON file under the per-user
//! Ketab data folder, keyed by a canonical document path. They therefore work
//! for every opened document, whether or not the optional library is enabled,
//! and never depend on a book having been imported into a database first.
//!
//! The on-disk format is human-readable and forward/backward tolerant:
//! unknown fields are ignored, missing fields fall back to defaults, and a
//! missing, corrupt or oversized file simply loads as empty. Writes go
//! through [`crate::settings::atomic_write`] so a crash cannot leave a
//! half-written annotations file behind.
//!
//! Besides the user's note text and bookmarked page indices, every note and
//! bookmark can carry a [`MarkContext`]: a snapshot of the typography in
//! effect when it was written plus an optional, opaque semantic text anchor
//! supplied by the document engine. The anchor is stored generically (it is
//! never interpreted here) so it stays independent of any particular layout.
//! Both parts are optional, which keeps annotation files written by older
//! versions loading exactly as before.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Current on-disk format version.
const STORE_VERSION: u32 = 1;

/// Upper bound for an annotations file we are willing to read. Anything
/// larger is treated as corrupt: the reader must stay responsive even if the
/// file was replaced by something unexpected.
const MAX_STORE_BYTES: u64 = 16 * 1024 * 1024;

/// A highlight in a reflowable EPUB, anchored to the book's canonical source
/// words rather than to screen positions. Both ends are half-open
/// `(word, character offset)` positions in the logical reading order, so the
/// same highlight survives font, size, spacing and mode changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpubHighlightRange {
    pub start_word: u32,
    pub start_offset: u32,
    pub end_word: u32,
    pub end_offset: u32,
}

impl EpubHighlightRange {
    /// True for a non-empty range in logical reading order.
    pub fn is_valid(&self) -> bool {
        (self.start_word, self.start_offset) < (self.end_word, self.end_offset)
    }
}

/// One highlighted line or run on a PDF page, in display-page coordinates.
/// Rendering maps it through the pane's screen rectangle, so it follows every
/// zoom in single-page, continuous and multi-page views.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PdfHighlightRect {
    pub page: u32,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl PdfHighlightRect {
    fn sanitize(&mut self) -> bool {
        if !(self.x0.is_finite()
            && self.y0.is_finite()
            && self.x1.is_finite()
            && self.y1.is_finite())
        {
            return false;
        }
        // Coordinates are normalized to the page. A finite rectangle outside
        // 0..=1 is from a wrong-scale/legacy writer, not a highlight we should
        // silently pin to the page edge: reject it instead of misplacing it.
        let eps = 1e-4;
        if self.x0 < -eps || self.y0 < -eps || self.x1 > 1.0 + eps || self.y1 > 1.0 + eps {
            return false;
        }
        self.x0 = self.x0.clamp(0.0, 1.0);
        self.x1 = self.x1.clamp(0.0, 1.0);
        self.y0 = self.y0.clamp(0.0, 1.0);
        self.y1 = self.y1.clamp(0.0, 1.0);
        self.x1 > self.x0 && self.y1 > self.y0
    }
}

/// Highlight entries for one document: known marks plus any raw entries this
/// version does not understand (for example a future "handwriting" anchor).
///
/// Reading is entry-by-entry so one unknown or damaged highlight can never
/// hide notes, bookmarks or other highlights. Unknown JSON entries are kept
/// verbatim and written back on save, so opening a newer library in an older
/// build and adding a note does not destroy data the newer build wrote.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StoredHighlights {
    known: Vec<Highlight>,
    unknown: Vec<serde_json::Value>,
}

impl StoredHighlights {
    pub fn is_empty(&self) -> bool {
        self.known.is_empty() && self.unknown.is_empty()
    }

    /// Largest numeric id used by either a known highlight or a preserved
    /// future/unknown entry. Unknown entries often carry the same `id` field
    /// (for example a future handwriting mark), so allocations must reserve
    /// those numbers as well.
    fn max_numeric_id(&self) -> u64 {
        let unknown_max = self
            .unknown
            .iter()
            .filter_map(|entry| entry.as_object()?.get("id")?.as_u64())
            .max()
            .unwrap_or(0);
        self.known
            .iter()
            .map(|h| h.id)
            .max()
            .unwrap_or(0)
            .max(unknown_max)
    }

    fn next_id(&self) -> u64 {
        self.max_numeric_id().saturating_add(1).max(1)
    }
}

impl From<Vec<Highlight>> for StoredHighlights {
    fn from(known: Vec<Highlight>) -> Self {
        Self {
            known,
            unknown: Vec::new(),
        }
    }
}

impl std::ops::Deref for StoredHighlights {
    type Target = Vec<Highlight>;
    fn deref(&self) -> &Self::Target {
        &self.known
    }
}

impl std::ops::DerefMut for StoredHighlights {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.known
    }
}

impl Serialize for StoredHighlights {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.known.len() + self.unknown.len()))?;
        for h in &self.known {
            seq.serialize_element(h)?;
        }
        for raw in &self.unknown {
            seq.serialize_element(raw)?;
        }
        seq.end()
    }
}

impl<'de> Deserialize<'de> for StoredHighlights {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let mut stored = Self::default();
        if let Some(entries) = raw.as_array() {
            for entry in entries {
                if entry.is_null() {
                    continue;
                }
                match serde_json::from_value::<Highlight>(entry.clone()) {
                    Ok(highlight) => stored.known.push(highlight),
                    Err(_) => stored.unknown.push(entry.clone()),
                }
            }
        }
        Ok(stored)
    }
}

/// What a persistent highlight is attached to.
///
/// EPUB highlights are semantic and resolve again after every reflow. PDF
/// highlights are page-space rectangles because a fixed PDF has no reflow;
/// coordinates are normalized to `0..=1` on each page so they remain valid at
/// any zoom and on any display size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HighlightAnchor {
    Epub(EpubHighlightRange),
    Pdf { rects: Vec<PdfHighlightRect> },
}

impl HighlightAnchor {
    fn sanitize(&mut self) -> bool {
        match self {
            HighlightAnchor::Epub(range) => range.is_valid(),
            HighlightAnchor::Pdf { rects } => {
                rects.retain_mut(PdfHighlightRect::sanitize);
                !rects.is_empty()
            }
        }
    }
}

/// A user-drawn text highlight: a chosen RGB colour over a document anchor.
/// The colour is stored without alpha; rendering applies a translucent wash
/// so the text underneath always stays readable in light and dark themes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Highlight {
    pub id: u64,
    pub color: [u8; 3],
    pub anchor: HighlightAnchor,
}

/// Notes and bookmarks belonging to one document.
///
/// Pages are zero-based indices into the document's page list. Notes are kept
/// sorted by page through the `BTreeMap`; bookmarks are unique and sorted
/// through the `BTreeSet`.
///
/// `note_contexts` and `bookmark_contexts` hold the optional saved context
/// (typography snapshot + semantic anchor) of the note/bookmark on that page.
/// They are kept in lock-step with the marks: a context only exists for a
/// page that is actually annotated, removing a mark removes its context, and
/// a context with neither part is never stored. Both maps are omitted from
/// the JSON when empty, so annotations without context serialize exactly like
/// the original format.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DocAnnotations {
    pub notes: BTreeMap<usize, String>,
    pub bookmarks: BTreeSet<usize>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub note_contexts: BTreeMap<usize, MarkContext>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub bookmark_contexts: BTreeMap<usize, MarkContext>,
    /// Colour highlights in creation order. Additive: files written before
    /// highlighting existed simply have no `highlights` key.
    #[serde(skip_serializing_if = "StoredHighlights::is_empty")]
    pub highlights: StoredHighlights,
}

impl DocAnnotations {
    fn is_empty(&self) -> bool {
        self.notes.is_empty()
            && self.bookmarks.is_empty()
            && self.note_contexts.is_empty()
            && self.bookmark_contexts.is_empty()
            && self.highlights.is_empty()
    }
}

/// Snapshot of the appearance-affecting typography settings.
///
/// The fields mirror [`crate::settings::FontSettings`] (`family` is the same
/// key, e.g. `"serif"`, `"sans"`, `"mono"` or `"custom:<id>"`); the custom
/// font definitions themselves stay in the application settings. Stored with
/// every note and bookmark so returning to it can restore the text settings
/// it was written under. Missing fields in hand-edited JSON fall back to the
/// application defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedTypography {
    pub family: String,
    pub size: f32,
    pub line_spacing: f32,
    pub letter_spacing: f32,
    pub paragraph_spacing: f32,
}

impl Default for SavedTypography {
    fn default() -> Self {
        // Keep these in step with `FontSettings::default()` in settings.rs.
        Self {
            family: "serif".into(),
            size: 30.0,
            line_spacing: 1.42,
            letter_spacing: 0.0,
            paragraph_spacing: 4.0,
        }
    }
}

impl SavedTypography {
    /// Capture the typography currently selected in `font`.
    pub fn from_font_settings(font: &crate::settings::FontSettings) -> Self {
        Self {
            family: font.family.clone(),
            size: font.size,
            line_spacing: font.line_spacing,
            letter_spacing: font.letter_spacing,
            paragraph_spacing: font.paragraph_spacing,
        }
    }

    /// Write this snapshot back into `font` and clamp it to the supported
    /// ranges through [`crate::settings::FontSettings::clamp`]. The custom
    /// font list on `font` is left untouched, so a `custom:<id>` family is
    /// kept when that font is still installed and falls back to `"serif"`
    /// when it is not. The caller is responsible for applying/reflowing the
    /// updated settings.
    pub fn apply_to(&self, font: &mut crate::settings::FontSettings) {
        font.family = self.family.clone();
        font.size = self.size;
        font.line_spacing = self.line_spacing;
        font.letter_spacing = self.letter_spacing;
        font.paragraph_spacing = self.paragraph_spacing;
        font.clamp();
    }

    /// Whether this snapshot is safe to persist and restore: a non-blank
    /// family key and finite numbers. Out-of-range finite values are allowed
    /// here and clamped by [`Self::apply_to`] when restored.
    fn is_valid(&self) -> bool {
        !self.family.trim().is_empty()
            && self.size.is_finite()
            && self.line_spacing.is_finite()
            && self.letter_spacing.is_finite()
            && self.paragraph_spacing.is_finite()
    }
}

/// Saved reading context of one note or bookmark.
///
/// * `typography` — the text settings in effect when the mark was written.
/// * `anchor` — an optional semantic text-anchor token produced by the
///   document engine. It is an opaque string for this module: stored,
///   round-tripped and handed back on jumps verbatim, never parsed.
///
/// A default (empty) context has neither part; such contexts are not stored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MarkContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typography: Option<SavedTypography>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
}

impl MarkContext {
    /// Build a context from an optional typography snapshot and anchor token.
    pub fn new(typography: Option<SavedTypography>, anchor: Option<String>) -> Self {
        Self { typography, anchor }
    }

    /// True when there is nothing to save (neither typography nor anchor).
    pub fn is_empty(&self) -> bool {
        self.typography.is_none() && self.anchor.is_none()
    }

    /// Normalize loaded/untrusted data: blank anchors count as absent and a
    /// typography snapshot that could not be restored (blank family or
    /// non-finite numbers) is dropped instead of poisoning the JSON file.
    fn sanitize(&mut self) {
        if self
            .anchor
            .as_deref()
            .is_some_and(|anchor| anchor.trim().is_empty())
        {
            self.anchor = None;
        }
        if self
            .typography
            .as_ref()
            .is_some_and(|typography| !typography.is_valid())
        {
            self.typography = None;
        }
    }
}

/// All annotations, grouped by [`doc_key`].
///
/// `path` is the file this store reads from and saves to; it is never
/// serialized and is ignored by equality comparisons.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AnnotationStore {
    pub version: u32,
    pub documents: BTreeMap<String, DocAnnotations>,
    #[serde(skip)]
    path: PathBuf,
}

impl Default for AnnotationStore {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            documents: BTreeMap::new(),
            path: annotations_path(),
        }
    }
}

impl PartialEq for AnnotationStore {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version && self.documents == other.documents
    }
}

/// Default location of the annotations file: `<data dir>/annotations.json`.
pub fn annotations_path() -> PathBuf {
    crate::settings::data_dir().join("annotations.json")
}

/// Stable key identifying the document at `path`.
///
/// Existing files are resolved with `canonicalize`, so the same file reached
/// through a relative path, a differently-cased path or a `..` segment maps
/// to one key. When canonicalization fails (for example the file was moved
/// after being opened) we fall back to an absolute path and finally the raw
/// path, so lookup never panics or fails.
///
/// On Windows the key is lowercase and uses forward slashes; the
/// extended-length `\\?\` prefix returned by `canonicalize` is stripped so the
/// key stays readable in the JSON file.
pub fn doc_key(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            return format!("//{rest}").replace('\\', "/").to_lowercase();
        }
        let without_prefix = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        without_prefix.replace('\\', "/").to_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

impl AnnotationStore {
    /// Load annotations for the current user from [`annotations_path`].
    #[allow(dead_code)]
    pub fn load() -> Self {
        Self::load_from(&annotations_path())
    }

    /// Load annotations from `path`, tolerating missing, corrupt and oversized
    /// files. The returned store always points at `path`, so a later
    /// [`AnnotationStore::save`] writes back there even if the file did not
    /// exist yet.
    pub fn load_from(path: &Path) -> Self {
        let store = Self {
            path: path.to_path_buf(),
            ..Self::default()
        };
        let Ok(meta) = std::fs::metadata(path) else {
            return store;
        };
        if !meta.is_file() || meta.len() > MAX_STORE_BYTES {
            return store;
        }
        let Ok(bytes) = std::fs::read(path) else {
            return store;
        };
        // Re-check the actual length: the file may have grown between the
        // metadata call and the read.
        if bytes.len() as u64 > MAX_STORE_BYTES {
            return store;
        }
        let Ok(mut parsed) = serde_json::from_slice::<AnnotationStore>(&bytes) else {
            return store;
        };
        // `path` is skipped by serde, so restore the caller's path explicitly.
        parsed.path = path.to_path_buf();
        parsed.sanitize();
        parsed
    }

    /// Save to the file this store was loaded from (or [`annotations_path`]
    /// for a default-constructed store).
    pub fn save(&self) -> Result<(), String> {
        if self.path.as_os_str().is_empty() {
            self.save_to(&annotations_path())
        } else {
            self.save_to(&self.path)
        }
    }

    /// Atomically write the store to `path`, creating parent folders as
    /// needed. The in-memory store is not modified.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let mut clean = self.clone();
        clean.path = path.to_path_buf();
        clean.sanitize();
        let mut bytes = serde_json::to_vec_pretty(&clean)
            .map_err(|e| format!("cannot encode annotations: {e}"))?;
        bytes.push(b'\n');
        crate::settings::atomic_write(path, &bytes)
    }

    /// Annotations for `key`, if the document has any.
    pub fn doc(&self, key: &str) -> Option<&DocAnnotations> {
        self.documents.get(key)
    }

    /// Note stored for `page`, or an empty string if the page has no note.
    pub fn note(&self, key: &str, page: usize) -> String {
        self.documents
            .get(key)
            .and_then(|doc| doc.notes.get(&page))
            .cloned()
            .unwrap_or_default()
    }

    /// Saved context (typography + semantic anchor) of the note on `page`, if
    /// that note has one. Notes created without context return `None`.
    pub fn note_context(&self, key: &str, page: usize) -> Option<&MarkContext> {
        self.documents
            .get(key)
            .and_then(|doc| doc.note_contexts.get(&page))
    }

    /// Saved context of the bookmark on `page`, if that bookmark has one.
    pub fn bookmark_context(&self, key: &str, page: usize) -> Option<&MarkContext> {
        self.documents
            .get(key)
            .and_then(|doc| doc.bookmark_contexts.get(&page))
    }

    /// Store `text` as the note for `page`.
    ///
    /// Whitespace-only text removes the note and its saved context. Any other
    /// text is stored verbatim (leading/trailing whitespace and line breaks
    /// are the user's). Editing an existing note through this context-less
    /// API keeps its saved context; a brand-new note has none. Use
    /// [`Self::set_note_with_context`] to attach or refresh a context in the
    /// same step. Returns `true` only when the stored value actually changed.
    pub fn set_note(&mut self, key: &str, page: usize, text: &str) -> bool {
        let existing = self
            .documents
            .get(key)
            .and_then(|doc| doc.notes.get(&page))
            .map(String::as_str);
        if text.trim().is_empty() {
            self.remove_note_entry(key, page)
        } else {
            if existing == Some(text) {
                return false;
            }
            self.documents
                .entry(key.to_owned())
                .or_default()
                .notes
                .insert(page, text.to_owned());
            true
        }
    }

    /// Store `text` as the note for `page` together with `context` (a
    /// typography snapshot and/or semantic anchor).
    ///
    /// * Non-blank text is stored verbatim. The context replaces any previous
    ///   context of that note; an empty context simply clears it.
    /// * Whitespace-only text removes the note **and** its context.
    ///
    /// Returns `true` when either the note text or the saved context changed
    /// (so callers know the store is dirty). A non-blank note is never left
    /// without its text, and a context is never stored without a note.
    pub fn set_note_with_context(
        &mut self,
        key: &str,
        page: usize,
        text: &str,
        context: &MarkContext,
    ) -> bool {
        if text.trim().is_empty() {
            return self.remove_note_entry(key, page);
        }
        let doc = self.documents.entry(key.to_owned()).or_default();
        let mut changed = false;
        if doc.notes.get(&page).map(String::as_str) != Some(text) {
            doc.notes.insert(page, text.to_owned());
            changed = true;
        }
        changed |= store_context(&mut doc.note_contexts, page, context);
        changed
    }

    /// Replace the saved context of the existing note on `page`.
    ///
    /// Does nothing and returns `false` when that page has no note (a context
    /// is never kept for a missing note). Passing an empty [`MarkContext`]
    /// clears the saved context. Returns `true` only when the context changed.
    #[allow(dead_code)]
    pub fn set_note_context(&mut self, key: &str, page: usize, context: &MarkContext) -> bool {
        let has_note = self.documents.get(key).is_some_and(|doc| {
            doc.notes
                .get(&page)
                .is_some_and(|text| !text.trim().is_empty())
        });
        if !has_note {
            return false;
        }
        let Some(doc) = self.documents.get_mut(key) else {
            return false;
        };
        store_context(&mut doc.note_contexts, page, context)
    }

    /// All non-empty notes for `key`, sorted by page.
    pub fn notes(&self, key: &str) -> Vec<(usize, String)> {
        self.documents
            .get(key)
            .map(|doc| {
                doc.notes
                    .iter()
                    .filter(|(_, text)| !text.trim().is_empty())
                    .map(|(page, text)| (*page, text.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Number of non-empty notes for `key`.
    #[allow(dead_code)]
    pub fn note_count(&self, key: &str) -> usize {
        self.documents
            .get(key)
            .map(|doc| {
                doc.notes
                    .values()
                    .filter(|text| !text.trim().is_empty())
                    .count()
            })
            .unwrap_or(0)
    }

    pub fn is_bookmarked(&self, key: &str, page: usize) -> bool {
        self.documents
            .get(key)
            .is_some_and(|doc| doc.bookmarks.contains(&page))
    }

    /// Toggle the bookmark on `page` and return its new state (`true` =
    /// bookmarked). Adding this way stores the bookmark without context;
    /// removing clears its saved context. See
    /// [`Self::toggle_bookmark_with_context`] for the context-aware variant.
    #[allow(dead_code)]
    pub fn toggle_bookmark(&mut self, key: &str, page: usize) -> bool {
        self.toggle_bookmark_with_context(key, page, &MarkContext::default())
    }

    /// Toggle the bookmark on `page` and return its new state (`true` =
    /// bookmarked). When the bookmark is added it is stored together with
    /// `context`; when it is removed its saved context is removed too.
    pub fn toggle_bookmark_with_context(
        &mut self,
        key: &str,
        page: usize,
        context: &MarkContext,
    ) -> bool {
        if self.is_bookmarked(key, page) {
            self.set_bookmark(key, page, false);
            false
        } else {
            self.add_bookmark_with_context(key, page, context);
            true
        }
    }

    /// Explicitly add or remove the bookmark on `page`.
    ///
    /// Adding a bookmark that already exists leaves its saved context alone;
    /// a new bookmark has no context until one is attached with
    /// [`Self::add_bookmark_with_context`] or [`Self::set_bookmark_context`].
    /// Removing a bookmark also removes its saved context.
    pub fn set_bookmark(&mut self, key: &str, page: usize, on: bool) {
        if on {
            self.documents
                .entry(key.to_owned())
                .or_default()
                .bookmarks
                .insert(page);
        } else {
            self.remove_bookmark_entry(key, page);
        }
    }

    /// Bookmark `page` and store `context` with it.
    ///
    /// If the page is already bookmarked only its context is refreshed (an
    /// empty context clears it). Returns `true` when the bookmark was newly
    /// added or the saved context changed.
    pub fn add_bookmark_with_context(
        &mut self,
        key: &str,
        page: usize,
        context: &MarkContext,
    ) -> bool {
        let doc = self.documents.entry(key.to_owned()).or_default();
        let added = doc.bookmarks.insert(page);
        let context_changed = store_context(&mut doc.bookmark_contexts, page, context);
        added || context_changed
    }

    /// Replace the saved context of the existing bookmark on `page`.
    ///
    /// Does nothing and returns `false` when that page is not bookmarked (a
    /// context is never kept for a missing bookmark). Passing an empty
    /// [`MarkContext`] clears the saved context. Returns `true` only when the
    /// context changed.
    #[allow(dead_code)]
    pub fn set_bookmark_context(&mut self, key: &str, page: usize, context: &MarkContext) -> bool {
        if !self.is_bookmarked(key, page) {
            return false;
        }
        let Some(doc) = self.documents.get_mut(key) else {
            return false;
        };
        store_context(&mut doc.bookmark_contexts, page, context)
    }

    /// All bookmarked pages for `key`, sorted ascending.
    pub fn bookmarks(&self, key: &str) -> Vec<usize> {
        self.documents
            .get(key)
            .map(|doc| doc.bookmarks.iter().copied().collect())
            .unwrap_or_default()
    }

    /// All persistent colour highlights for `key`, in creation order.
    /// Later highlights paint on top of earlier ones.
    pub fn highlights(&self, key: &str) -> &[Highlight] {
        self.documents
            .get(key)
            .map(|doc| doc.highlights.as_slice())
            .unwrap_or(&[])
    }

    /// Highlight the anchored text in `color` (RGB).
    ///
    /// Drawing over the exact same anchor updates that highlight's colour
    /// instead of stacking an identical copy; partially overlapping ranges
    /// remain separate so each can be recoloured or removed on its own.
    /// Returns `(id, changed)`. Invalid anchors are ignored and return
    /// `(0, false)`.
    pub fn add_highlight(
        &mut self,
        key: &str,
        anchor: HighlightAnchor,
        color: [u8; 3],
    ) -> (u64, bool) {
        let mut anchor = anchor;
        if !anchor.sanitize() {
            return (0, false);
        }
        let doc = self.documents.entry(key.to_owned()).or_default();
        if let Some(existing) = doc.highlights.iter_mut().find(|h| h.anchor == anchor) {
            if existing.color == color {
                return (existing.id, false);
            }
            existing.color = color;
            return (existing.id, true);
        }
        let next = doc.highlights.next_id();
        doc.highlights.push(Highlight {
            id: next,
            color,
            anchor,
        });
        (next, true)
    }

    /// Recolour one highlight. Returns `true` only when the colour changed.
    pub fn recolor_highlight(&mut self, key: &str, id: u64, color: [u8; 3]) -> bool {
        let Some(highlight) = self
            .documents
            .get_mut(key)
            .and_then(|d| d.highlights.iter_mut().find(|h| h.id == id))
        else {
            return false;
        };
        if highlight.color == color {
            return false;
        }
        highlight.color = color;
        true
    }

    /// Remove one highlight. Returns `true` when it existed. The document
    /// entry is dropped once it has neither notes, bookmarks nor highlights.
    pub fn remove_highlight(&mut self, key: &str, id: u64) -> bool {
        let Some(doc) = self.documents.get_mut(key) else {
            return false;
        };
        let before = doc.highlights.len();
        doc.highlights.retain(|h| h.id != id);
        if doc.highlights.len() == before {
            return false;
        }
        if doc.is_empty() {
            self.documents.remove(key);
        }
        true
    }

    /// Remove the note on `page` and its saved context. Returns `true` when
    /// anything was removed; drops the document entry once nothing is left.
    fn remove_note_entry(&mut self, key: &str, page: usize) -> bool {
        let Some(doc) = self.documents.get_mut(key) else {
            return false;
        };
        let removed_note = doc.notes.remove(&page).is_some();
        let removed_context = doc.note_contexts.remove(&page).is_some();
        if !removed_note && !removed_context {
            return false;
        }
        if doc.is_empty() {
            self.documents.remove(key);
        }
        true
    }

    /// Remove the bookmark on `page` and its saved context. Returns `true`
    /// when anything was removed; drops the document entry once nothing is
    /// left.
    fn remove_bookmark_entry(&mut self, key: &str, page: usize) -> bool {
        let Some(doc) = self.documents.get_mut(key) else {
            return false;
        };
        let removed_bookmark = doc.bookmarks.remove(&page);
        let removed_context = doc.bookmark_contexts.remove(&page).is_some();
        if !removed_bookmark && !removed_context {
            return false;
        }
        if doc.is_empty() {
            self.documents.remove(key);
        }
        true
    }

    /// Repair loaded data: drop whitespace-only notes, their contexts and the
    /// contexts of any bookmark that no longer exists; drop documents that
    /// have neither notes nor bookmarks; normalize empty contexts; and give a
    /// zero/missing version its current value. Non-empty note text is
    /// preserved exactly, and valid contexts are preserved verbatim.
    fn sanitize(&mut self) {
        if self.version == 0 {
            self.version = STORE_VERSION;
        }
        for doc in self.documents.values_mut() {
            let DocAnnotations {
                notes,
                bookmarks,
                note_contexts,
                bookmark_contexts,
                highlights,
            } = doc;
            notes.retain(|_, text| !text.trim().is_empty());
            for context in note_contexts
                .values_mut()
                .chain(bookmark_contexts.values_mut())
            {
                context.sanitize();
            }
            note_contexts.retain(|page, context| notes.contains_key(page) && !context.is_empty());
            bookmark_contexts
                .retain(|page, context| bookmarks.contains(page) && !context.is_empty());
            highlights.retain_mut(|h| h.anchor.sanitize());
            // Ids identify a highlight for recolouring/removal. Repair zero or
            // duplicate ids from hand-edited files while preserving order.
            // Reserve numeric ids used by preserved unknown entries too, so a
            // repaired known mark can never collide with a future highlight.
            let mut next_id = highlights.next_id();
            let mut seen: BTreeSet<u64> = highlights
                .unknown
                .iter()
                .filter_map(|entry| entry.as_object()?.get("id")?.as_u64())
                .collect();
            for h in highlights.known.iter_mut() {
                if h.id == 0 || !seen.insert(h.id) {
                    while seen.contains(&next_id) {
                        next_id = next_id.saturating_add(1);
                    }
                    h.id = next_id;
                    seen.insert(h.id);
                    next_id = next_id.saturating_add(1);
                }
            }
        }
        self.documents.retain(|_, doc| !doc.is_empty());
    }
}

/// Insert, replace or clear the context stored for `page` in `map`.
///
/// An empty context is represented by the absence of an entry, and incoming
/// data is normalized exactly like loaded data. Returns `true` when the
/// stored context changed.
fn store_context(
    map: &mut BTreeMap<usize, MarkContext>,
    page: usize,
    context: &MarkContext,
) -> bool {
    let mut clean = context.clone();
    clean.sanitize();
    if clean.is_empty() {
        map.remove(&page).is_some()
    } else if map.get(&page) == Some(&clean) {
        false
    } else {
        map.insert(page, clean);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{CustomFont, FontSettings};
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    /// Unique temporary directory with automatic cleanup on drop.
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
                "ketab-annotations-{tag}-{}-{unique}-{nanos}",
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

    #[test]
    fn defaults_match_the_public_contract() {
        let store = AnnotationStore::default();
        assert_eq!(store.version, STORE_VERSION);
        assert_eq!(store.version, 1);
        assert!(store.documents.is_empty());
        assert_eq!(store.path, annotations_path());
        assert_eq!(
            store,
            AnnotationStore::load_from(
                &std::env::temp_dir().join("ketab-annotations-definitely-missing.json")
            )
        );
    }

    #[test]
    fn set_note_trims_only_whitespace_and_reports_changes() {
        let mut store = AnnotationStore::default();
        assert_eq!(store.note("book", 0), "");
        assert_eq!(store.note_count("book"), 0);

        assert!(store.set_note("book", 0, "Hello"));
        assert!(
            !store.set_note("book", 0, "Hello"),
            "same text is not a change"
        );
        assert_eq!(store.note("book", 0), "Hello");

        // Exact user text is kept, including edge whitespace and line breaks.
        let exact = "  leading and trailing  \r\n\r\nsecond paragraph\t\n";
        assert!(store.set_note("book", 0, exact));
        assert_eq!(store.note("book", 0), exact);
        assert_eq!(store.note_count("book"), 1);

        assert!(store.set_note("book", 1, "Another page"));
        assert_eq!(store.note_count("book"), 2);

        // Whitespace-only removes the note and reports the change once.
        assert!(store.set_note("book", 0, "  \n\t  "));
        assert!(
            !store.set_note("book", 0, "   "),
            "removing a missing note is not a change"
        );
        assert!(
            !store.set_note("book", 7, "   "),
            "never stored, so nothing changed"
        );
        assert_eq!(store.note("book", 0), "");
        assert_eq!(store.note_count("book"), 1);

        // Removing the last note removes the now-empty document entry.
        assert!(store.set_note("book", 1, ""));
        assert!(store.doc("book").is_none());
        assert_eq!(store.note_count("book"), 0);
        assert!(!store.set_note("missing", 0, ""));

        // The returned note is an owned copy.
        assert!(store.set_note("copy", 2, "original"));
        let mut copy = store.note("copy", 2);
        copy.push_str(" mutated");
        assert_eq!(store.note("copy", 2), "original");
    }

    #[test]
    fn notes_are_sorted_and_skip_blank_entries() {
        let mut store = AnnotationStore::default();
        for (page, text) in [(10usize, "ten"), (2, "two"), (5, "five"), (0, "zero")] {
            assert!(store.set_note("sorted", page, text));
        }
        // Externally inserted whitespace-only notes must not surface either.
        store
            .documents
            .get_mut("sorted")
            .unwrap()
            .notes
            .insert(3, "   \n".into());
        let notes = store.notes("sorted");
        assert_eq!(
            notes,
            vec![
                (0, "zero".to_string()),
                (2, "two".to_string()),
                (5, "five".to_string()),
                (10, "ten".to_string()),
            ]
        );
        assert_eq!(store.note_count("sorted"), 4);
        assert!(store.notes("absent").is_empty());
        assert_eq!(store.note_count("absent"), 0);
    }

    #[test]
    fn bookmarks_are_sorted_unique_and_toggle_returns_new_state() {
        let mut store = AnnotationStore::default();
        assert!(!store.is_bookmarked("book", 4));
        assert!(
            store.toggle_bookmark("book", 4),
            "toggle on an unbookmarked page adds it and returns the new state"
        );
        assert!(store.is_bookmarked("book", 4));
        assert!(store.toggle_bookmark("book", 1));
        assert!(store.toggle_bookmark("book", 9));
        assert_eq!(store.bookmarks("book"), vec![1, 4, 9]);

        assert!(
            !store.toggle_bookmark("book", 4),
            "toggling an existing bookmark removes it"
        );
        assert!(!store.is_bookmarked("book", 4));
        assert_eq!(store.bookmarks("book"), vec![1, 9]);

        store.set_bookmark("book", 2, true);
        store.set_bookmark("book", 2, true);
        assert_eq!(store.bookmarks("book"), vec![1, 2, 9]);
        store.set_bookmark("book", 2, false);
        assert_eq!(store.bookmarks("book"), vec![1, 9]);
        store.set_bookmark("book", 99, false);
        assert_eq!(store.bookmarks("book"), vec![1, 9]);
        assert!(store.bookmarks("absent").is_empty());
        assert!(!store.is_bookmarked("absent", 0));

        // Notes keep a document alive when its last bookmark is removed.
        assert!(store.set_note("mixed", 3, "keep me"));
        assert!(store.toggle_bookmark("mixed", 3));
        assert!(!store.toggle_bookmark("mixed", 3));
        assert!(store.doc("mixed").is_some());
        assert_eq!(store.note("mixed", 3), "keep me");
        // ...and removing the last note keeps its bookmark.
        assert!(store.toggle_bookmark("mixed", 3));
        assert!(store.set_note("mixed", 3, ""));
        assert_eq!(store.bookmarks("mixed"), vec![3]);
        // Removing the final bookmark drops the empty document entry, while
        // the unrelated "book" document is left untouched.
        assert!(!store.toggle_bookmark("mixed", 3));
        assert!(store.doc("mixed").is_none());
        assert_eq!(store.documents.len(), 1);
        assert_eq!(store.bookmarks("book"), vec![1, 9]);
        assert!(store.notes("book").is_empty());
    }

    #[test]
    fn save_to_load_from_roundtrip_and_save_uses_loaded_path() {
        let dir = TempDir::new("roundtrip");
        let path_a = dir.file("annotations-a.json");
        let path_b = dir.file("nested").join("annotations-b.json");

        let mut store = AnnotationStore::load_from(&path_a);
        assert_eq!(store, AnnotationStore::default());
        assert_eq!(store.note("doc/a", 0), "");

        let exact = "  Line one.\nLine two with trailing spaces   \n";
        assert!(store.set_note("doc/a", 12, exact));
        assert!(store.set_note("doc/a", 3, "Early page"));
        assert!(store.set_note("doc/b", 0, "Other document"));
        assert!(store.toggle_bookmark("doc/a", 8));
        assert!(store.toggle_bookmark("doc/a", 1));
        assert!(store.toggle_bookmark("doc/b", 0));

        store
            .save()
            .expect("save() writes the path supplied to load_from");
        assert!(
            path_a.is_file(),
            "load_from must set the path save() writes to"
        );
        assert!(!path_b.exists());

        let loaded = AnnotationStore::load_from(&path_a);
        assert_eq!(loaded, store);
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.note("doc/a", 12), exact);
        assert_eq!(
            loaded.notes("doc/a"),
            vec![(3, "Early page".to_string()), (12, exact.to_string())]
        );
        assert_eq!(loaded.bookmarks("doc/a"), vec![1, 8]);
        assert_eq!(loaded.note("doc/b", 0), "Other document");

        // save_to writes the requested path; loading from there retargets save().
        store
            .save_to(&path_b)
            .expect("save_to creates missing parent folders");
        assert!(path_b.is_file());
        let mut retargeted = AnnotationStore::load_from(&path_b);
        assert_eq!(retargeted, store);
        assert!(retargeted.set_note("doc/a", 3, "Edited on the second path"));
        retargeted.save().expect("save() follows the second path");
        let reread_b = AnnotationStore::load_from(&path_b);
        assert_eq!(reread_b.note("doc/a", 3), "Edited on the second path");
        assert_eq!(
            AnnotationStore::load_from(&path_a).note("doc/a", 3),
            "Early page"
        );
        assert_eq!(retargeted, reread_b);

        // Equality ignores the path, so stores at different locations compare equal.
        let mut copy = reread_b.clone();
        copy.path = PathBuf::from("somewhere-else.json");
        assert_eq!(copy, reread_b);
        assert!(copy.set_note("doc/a", 3, "Changed"));
        assert_ne!(copy, reread_b);
    }

    #[test]
    fn missing_corrupt_and_oversized_files_load_as_empty() {
        let dir = TempDir::new("tolerant");
        let missing = dir.file("missing.json");
        let empty = AnnotationStore::load_from(&missing);
        assert_eq!(empty.version, 1);
        assert!(empty.documents.is_empty());
        assert_eq!(empty, AnnotationStore::default());

        let path = dir.file("annotations.json");
        for junk in [
            &b""[..],
            &b"not json at all"[..],
            &b"{\"version\":1,\"documents\":{\"k\":{\"notes\":{\"0\":\"unterminated"[..],
            &b"{\"version\":\"one\",\"documents\":{}}"[..],
            &b"[1,2,3]"[..],
            &b"{\"version\":1,\"documents\":[]}"[..],
        ] {
            fs::write(&path, junk).unwrap();
            let store = AnnotationStore::load_from(&path);
            assert_eq!(
                store,
                AnnotationStore::default(),
                "corrupt input must load empty: {:?}",
                String::from_utf8_lossy(junk)
            );
            assert_eq!(store.version, 1);
            // Even after corruption, the path is remembered for the next save.
            fs::remove_file(&path).unwrap();
            let mut recovered = AnnotationStore::load_from(&path);
            assert!(recovered.set_note("k", 0, "fresh"));
            recovered
                .save()
                .expect("save() after loading a missing file writes there");
            assert_eq!(AnnotationStore::load_from(&path).note("k", 0), "fresh");
        }

        // Oversized files are rejected without parsing.
        let oversized = vec![b' '; MAX_STORE_BYTES as usize + 1];
        fs::write(&path, &oversized).unwrap();
        assert_eq!(
            AnnotationStore::load_from(&path),
            AnnotationStore::default()
        );
        fs::remove_file(&path).unwrap();

        // A directory at the target path is not a readable file.
        let directory = dir.file("a-directory");
        fs::create_dir_all(&directory).unwrap();
        assert_eq!(
            AnnotationStore::load_from(&directory),
            AnnotationStore::default()
        );
    }

    #[test]
    fn load_sanitizes_blank_notes_and_empty_documents_but_keeps_text_exact() {
        let dir = TempDir::new("sanitize");
        let path = dir.file("annotations.json");
        let json = r#"{
            "version": 0,
            "future_field": {"ignored": true},
            "documents": {
                "keep": {
                    "notes": {"2": "  padded text  ", "4": "   ", "5": "", "6": "line\nbreak"},
                    "bookmarks": [9, 1, 9],
                    "extra": 42
                },
                "only-blank-notes": {"notes": {"0": " \t\n "}, "bookmarks": []},
                "only-bookmarks": {"notes": {}, "bookmarks": [3]}
            }
        }"#;
        fs::write(&path, json).unwrap();
        let store = AnnotationStore::load_from(&path);
        assert_eq!(
            store.version, 1,
            "zero version is repaired to the current version"
        );
        assert_eq!(store.documents.len(), 2);
        assert!(store.doc("only-blank-notes").is_none());
        let keep = store.doc("keep").expect("document with content survives");
        assert_eq!(keep.notes.len(), 2);
        assert_eq!(
            keep.notes.get(&2).map(String::as_str),
            Some("  padded text  ")
        );
        assert_eq!(keep.notes.get(&6).map(String::as_str), Some("line\nbreak"));
        assert_eq!(
            keep.bookmarks.iter().copied().collect::<Vec<_>>(),
            vec![1, 9]
        );
        assert_eq!(store.bookmarks("only-bookmarks"), vec![3]);

        // A file with no fields at all uses defaults.
        fs::write(&path, "{}").unwrap();
        let defaults = AnnotationStore::load_from(&path);
        assert_eq!(defaults.version, 1);
        assert!(defaults.documents.is_empty());

        // Saving a hand-mutated store sanitizes what reaches disk.
        let mut dirty = AnnotationStore::load_from(&path);
        dirty.version = 0;
        dirty.documents.insert(
            "raw".into(),
            DocAnnotations {
                notes: BTreeMap::from([(0, "   ".into()), (1, " real ".into())]),
                bookmarks: BTreeSet::new(),
                ..DocAnnotations::default()
            },
        );
        dirty
            .documents
            .insert("blank".into(), DocAnnotations::default());
        dirty.save().expect("save");
        let reread = AnnotationStore::load_from(&path);
        assert_eq!(reread.version, 1);
        assert_eq!(reread.note("raw", 0), "");
        assert_eq!(reread.note("raw", 1), " real ");
        assert!(reread.doc("blank").is_none());
    }

    #[test]
    fn doc_key_matches_relative_and_absolute_paths_and_lowercases_on_windows() {
        // A unique folder under the build directory so a genuinely relative
        // path can be formed without touching process environment variables.
        let cwd = std::env::current_dir().expect("current dir");
        let unique = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir_name = format!("ketab-doc-key-test-{}-{unique}-{nanos}", std::process::id());
        let rel_dir = PathBuf::from("target")
            .join("annotation-test-tmp")
            .join(&dir_name);
        let abs_dir = cwd.join(&rel_dir);
        fs::create_dir_all(&abs_dir).expect("create key test dir");

        let rel_file = rel_dir.join("Book One.pdf");
        let abs_file = abs_dir.join("Book One.pdf");
        let other_file = abs_dir.join("Book Two.pdf");
        fs::write(&abs_file, b"one").unwrap();
        fs::write(&other_file, b"two").unwrap();

        let rel_key = doc_key(&rel_file);
        let abs_key = doc_key(&abs_file);
        assert_eq!(
            rel_key, abs_key,
            "relative and absolute paths to the same file share one key"
        );
        assert_ne!(
            abs_key,
            doc_key(&other_file),
            "different files get different keys"
        );
        assert!(!abs_key.is_empty());
        assert!(
            !abs_key.contains('\\'),
            "keys prefer forward slashes: {abs_key}"
        );
        #[cfg(windows)]
        assert_eq!(
            abs_key,
            abs_key.to_lowercase(),
            "Windows keys are lowercase"
        );
        assert_eq!(doc_key(&abs_file), abs_key, "keys are stable");

        // A path with a detour through `..` canonicalizes to the same key.
        let detour = abs_dir.join("..").join(&dir_name).join("Book One.pdf");
        assert_eq!(doc_key(&detour), abs_key);

        // Missing files still produce a deterministic, non-panicking key.
        let missing = abs_dir.join("Not There.pdf");
        let missing_key = doc_key(&missing);
        assert_eq!(missing_key, doc_key(&missing));
        assert_ne!(missing_key, abs_key);

        let _ = fs::remove_dir_all(&abs_dir);
        // Best-effort cleanup of the empty parents we created.
        let _ = fs::remove_dir(
            abs_dir
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_default(),
        );
        let _ = fs::remove_dir(cwd.join("target").join("annotation-test-tmp"));
    }

    fn sans_typography() -> SavedTypography {
        SavedTypography {
            family: "sans".into(),
            size: 38.0,
            line_spacing: 1.8,
            letter_spacing: 0.6,
            paragraph_spacing: 10.0,
        }
    }

    fn full_context() -> MarkContext {
        MarkContext::new(
            Some(sans_typography()),
            Some("epub:flow:v1:para=12:word=345:y=0.250".into()),
        )
    }

    #[test]
    fn saved_typography_defaults_and_font_settings_conversion() {
        let defaults = SavedTypography::default();
        assert_eq!(
            defaults,
            SavedTypography {
                family: "serif".into(),
                size: 30.0,
                line_spacing: 1.42,
                letter_spacing: 0.0,
                paragraph_spacing: 4.0
            }
        );
        // The snapshot defaults must match the application's typography defaults.
        let app_defaults = FontSettings::default();
        assert_eq!(SavedTypography::from_font_settings(&app_defaults), defaults);
        assert_eq!(
            SavedTypography::from_font_settings(&FontSettings::default()),
            SavedTypography {
                family: "serif".into(),
                size: 30.0,
                line_spacing: 1.42,
                letter_spacing: 0.0,
                paragraph_spacing: 4.0
            }
        );

        // Missing typography fields in JSON fall back to those defaults; unknown
        // fields are ignored.
        let partial: SavedTypography = serde_json::from_str(
            r#"{"family":"mono","size":22.0,"future_setting":{"ignored":true}}"#,
        )
        .expect("partial typography");
        assert_eq!(
            partial,
            SavedTypography {
                family: "mono".into(),
                size: 22.0,
                ..SavedTypography::default()
            }
        );
        assert_eq!(
            serde_json::from_str::<SavedTypography>("{}").unwrap(),
            defaults
        );
        assert_eq!(
            serde_json::from_str::<SavedTypography>(r#"{"size":42}"#).unwrap(),
            SavedTypography {
                size: 42.0,
                ..defaults.clone()
            }
        );

        // Snapshot -> JSON -> snapshot is lossless.
        let saved = SavedTypography::from_font_settings(&FontSettings {
            family: "custom:vazir".into(),
            size: 42.5,
            line_spacing: 1.9,
            letter_spacing: 0.8,
            paragraph_spacing: 12.0,
            custom: Vec::new(),
        });
        assert_eq!(saved.family, "custom:vazir");
        let json = serde_json::to_string(&saved).unwrap();
        assert_eq!(
            serde_json::from_str::<SavedTypography>(&json).unwrap(),
            saved
        );
    }

    #[test]
    fn saved_typography_apply_to_restores_clamps_and_keeps_custom_fonts() {
        let custom = vec![CustomFont {
            id: "vazir".into(),
            name: "Vazirmatn".into(),
            file: "vazir.ttf".into(),
        }];
        let original = FontSettings {
            family: "custom:vazir".into(),
            size: 42.0,
            line_spacing: 1.9,
            letter_spacing: 0.8,
            paragraph_spacing: 12.0,
            custom: custom.clone(),
        };
        let saved = SavedTypography::from_font_settings(&original);
        assert_eq!(
            saved,
            SavedTypography {
                family: "custom:vazir".into(),
                size: 42.0,
                line_spacing: 1.9,
                letter_spacing: 0.8,
                paragraph_spacing: 12.0
            }
        );

        // Restoring into different settings reproduces the saved appearance and
        // never touches the installed custom-font definitions.
        let mut target = FontSettings {
            family: "sans".into(),
            size: 18.0,
            line_spacing: 1.0,
            letter_spacing: -1.0,
            paragraph_spacing: 0.0,
            custom: custom.clone(),
        };
        saved.apply_to(&mut target);
        assert_eq!(SavedTypography::from_font_settings(&target), saved);
        assert_eq!(target.custom, custom);

        // A custom family that is no longer installed falls back to the default
        // family while every numeric setting is still restored.
        let mut missing = FontSettings::default();
        saved.apply_to(&mut missing);
        assert_eq!(missing.family, "serif");
        assert_eq!(
            (
                missing.size,
                missing.line_spacing,
                missing.letter_spacing,
                missing.paragraph_spacing
            ),
            (42.0, 1.9, 0.8, 12.0)
        );

        // Out-of-range and non-finite values are clamped like the settings UI does.
        let wild = SavedTypography {
            family: "sans".into(),
            size: 999.0,
            line_spacing: 9.0,
            letter_spacing: -5.0,
            paragraph_spacing: 99.0,
        };
        let mut target = FontSettings::default();
        wild.apply_to(&mut target);
        assert_eq!(target.family, "sans");
        assert_eq!(
            (
                target.size,
                target.line_spacing,
                target.letter_spacing,
                target.paragraph_spacing
            ),
            (64.0, 2.6, -1.0, 32.0)
        );

        let broken = SavedTypography {
            family: "mono".into(),
            size: f32::NAN,
            line_spacing: f32::INFINITY,
            letter_spacing: 1.0,
            paragraph_spacing: 8.0,
        };
        let mut target = FontSettings::default();
        broken.apply_to(&mut target);
        assert_eq!(target.family, "mono");
        assert_eq!(
            (
                target.size,
                target.line_spacing,
                target.letter_spacing,
                target.paragraph_spacing
            ),
            (30.0, 1.42, 1.0, 8.0)
        );

        // A blank saved family restores as the default family.
        let mut target = FontSettings {
            family: "mono".into(),
            ..FontSettings::default()
        };
        SavedTypography {
            family: "  ".into(),
            ..SavedTypography::default()
        }
        .apply_to(&mut target);
        assert_eq!(target.family, "serif");
    }

    #[test]
    fn optional_typography_round_trips_and_restores_for_notes_and_bookmarks() {
        use crate::fonts::OPTIONAL_FONTS;
        for entry in &OPTIONAL_FONTS {
            let original = FontSettings {
                family: entry.key.into(),
                size: 41.0,
                line_spacing: 1.85,
                letter_spacing: 0.4,
                paragraph_spacing: 11.0,
                custom: Vec::new(),
            };
            let saved = SavedTypography::from_font_settings(&original);
            assert_eq!(saved.family, entry.key);
            // Mark contexts (the payload stored with every note/bookmark) are
            // plain JSON; the optional family key and numbers survive the trip.
            let context = MarkContext::new(
                Some(saved.clone()),
                Some("epub:flow:v1:para=3:word=9:y=0.125".into()),
            );
            let json = serde_json::to_string(&context).unwrap();
            let reloaded: MarkContext = serde_json::from_str(&json).unwrap();
            assert_eq!(reloaded, context);
            let restored = reloaded
                .typography
                .expect("optional typography survives JSON");
            assert_eq!(restored, saved);

            // Returning to the note/bookmark restores the optional family and
            // every numeric setting, not the generic serif fallback.
            let mut target = FontSettings {
                family: "serif".into(),
                size: 18.0,
                line_spacing: 1.0,
                letter_spacing: -1.0,
                paragraph_spacing: 0.0,
                custom: Vec::new(),
            };
            restored.apply_to(&mut target);
            assert_eq!(target, original, "{} must be restored exactly", entry.key);

            // A bare optional key always restores the built-in, even when a
            // custom entry happens to carry the same id.
            let colliding = vec![CustomFont {
                id: entry.key.into(),
                name: "Imported".into(),
                file: "imported.ttf".into(),
            }];
            let mut with_collision = FontSettings {
                family: "sans".into(),
                custom: colliding,
                ..Default::default()
            };
            restored.apply_to(&mut with_collision);
            assert_eq!(with_collision.family, entry.key);
            // The explicit custom:<id> spelling stays distinct: it restores the
            // imported font when installed and falls back to serif when absent.
            let custom_saved = SavedTypography {
                family: format!("custom:{}", entry.key),
                ..SavedTypography::default()
            };
            let mut custom_installed = FontSettings {
                family: "serif".into(),
                custom: with_collision.custom.clone(),
                ..Default::default()
            };
            custom_saved.apply_to(&mut custom_installed);
            assert_eq!(custom_installed.family, format!("custom:{}", entry.key));
            let mut custom_missing = FontSettings::default();
            custom_saved.apply_to(&mut custom_missing);
            assert_eq!(custom_missing.family, "serif");
        }
    }

    #[test]
    fn legacy_annotations_json_without_contexts_loads_and_resaves_without_context_maps() {
        let dir = TempDir::new("legacy-context");
        let path = dir.file("annotations.json");
        let legacy = r#"{
            "version": 1,
            "documents": {
                "old/book.epub": {
                    "notes": {"2": "Legacy note", "7": "Another legacy note"},
                    "bookmarks": [0, 2, 7]
                }
            }
        }"#;
        fs::write(&path, legacy).unwrap();
        let store = AnnotationStore::load_from(&path);
        assert_eq!(store.note("old/book.epub", 2), "Legacy note");
        assert_eq!(
            store.notes("old/book.epub"),
            vec![
                (2, "Legacy note".to_string()),
                (7, "Another legacy note".to_string())
            ]
        );
        assert_eq!(store.bookmarks("old/book.epub"), vec![0, 2, 7]);
        for page in [2, 7] {
            assert!(
                store.note_context("old/book.epub", page).is_none(),
                "old notes load without context"
            );
        }
        for page in [0, 2, 7] {
            assert!(
                store.bookmark_context("old/book.epub", page).is_none(),
                "old bookmarks load without context"
            );
        }
        let doc = store.doc("old/book.epub").unwrap();
        assert!(doc.note_contexts.is_empty());
        assert!(doc.bookmark_contexts.is_empty());

        // Saving marks that have no context writes exactly the old shape: the
        // context maps are omitted entirely.
        store.save_to(&path).expect("save legacy-shaped store");
        let raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let saved_doc = &raw["documents"]["old/book.epub"];
        assert!(
            saved_doc.get("note_contexts").is_none(),
            "no note_contexts key when empty: {saved_doc}"
        );
        assert!(
            saved_doc.get("bookmark_contexts").is_none(),
            "no bookmark_contexts key when empty: {saved_doc}"
        );
        assert_eq!(saved_doc["notes"]["2"], "Legacy note");
        assert_eq!(saved_doc["bookmarks"], serde_json::json!([0, 2, 7]));
        assert_eq!(AnnotationStore::load_from(&path), store);

        // Contextless mark APIs keep working and never invent a context.
        let mut fresh = AnnotationStore::default();
        assert!(fresh.set_note("new", 0, "Plain note"));
        assert!(fresh.toggle_bookmark("new", 0));
        assert!(fresh.note_context("new", 0).is_none());
        assert!(fresh.bookmark_context("new", 0).is_none());
    }

    #[test]
    fn note_and_bookmark_contexts_roundtrip_through_json() {
        let dir = TempDir::new("contexts-roundtrip");
        let path = dir.file("annotations.json");
        let mut store = AnnotationStore::load_from(&path);
        let note_ctx = MarkContext::new(
            Some(sans_typography()),
            Some("epub-anchor:note:کتاب 12/345".into()),
        );
        let typography_only = MarkContext::new(Some(SavedTypography::default()), None);
        let anchor_only = MarkContext::new(None, Some("epub-anchor:only".into()));

        assert!(store.set_note_with_context("doc/a", 4, "With typography and anchor", &note_ctx));
        assert!(store.set_note_with_context("doc/a", 9, "Typography only", &typography_only));
        assert!(store.set_note("doc/a", 2, "Legacy note without context"));
        assert!(store.add_bookmark_with_context("doc/a", 4, &anchor_only));
        assert!(store.add_bookmark_with_context("doc/a", 1, &note_ctx));
        store.set_bookmark("doc/a", 8, true);

        store.save().expect("save contexts");
        let raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let doc = &raw["documents"]["doc/a"];

        // Exact on-disk field names for a full note context.
        let note = &doc["note_contexts"]["4"];
        assert_eq!(note["typography"]["family"], "sans");
        assert_eq!(note["typography"]["size"].as_f64(), Some(38.0));
        assert_eq!(note["typography"]["line_spacing"].as_f64(), Some(1.8));
        assert_eq!(note["typography"]["letter_spacing"].as_f64(), Some(0.6));
        assert_eq!(note["typography"]["paragraph_spacing"].as_f64(), Some(10.0));
        assert_eq!(note["anchor"], "epub-anchor:note:کتاب 12/345");
        // Absent parts are omitted, pages without context have no entry.
        let typography_only = &doc["note_contexts"]["9"];
        assert_eq!(typography_only["typography"]["family"], "serif");
        assert_eq!(typography_only["typography"]["size"].as_f64(), Some(30.0));
        assert_eq!(
            typography_only["typography"]["line_spacing"].as_f64(),
            Some(1.42)
        );
        assert_eq!(
            typography_only["typography"]["letter_spacing"].as_f64(),
            Some(0.0)
        );
        assert_eq!(
            typography_only["typography"]["paragraph_spacing"].as_f64(),
            Some(4.0)
        );
        assert!(typography_only.get("anchor").is_none());
        assert!(doc["note_contexts"].get("2").is_none());

        let anchor_only = &doc["bookmark_contexts"]["4"];
        assert_eq!(anchor_only["anchor"], "epub-anchor:only");
        assert!(anchor_only.get("typography").is_none());
        assert_eq!(
            doc["bookmark_contexts"]["1"]["typography"]["family"],
            "sans"
        );
        assert_eq!(
            doc["bookmark_contexts"]["1"]["anchor"],
            "epub-anchor:note:کتاب 12/345"
        );
        assert!(doc["bookmark_contexts"].get("8").is_none());
        assert_eq!(doc["bookmarks"], serde_json::json!([1, 4, 8]));
        assert_eq!(doc["notes"]["2"], "Legacy note without context");

        // Loading restores the complete store, including both context maps.
        let loaded = AnnotationStore::load_from(&path);
        assert_eq!(loaded, store);
        assert_eq!(loaded.note_context("doc/a", 4), Some(&note_ctx));
        assert_eq!(
            loaded.note_context("doc/a", 9),
            Some(&MarkContext::new(Some(SavedTypography::default()), None))
        );
        assert!(loaded.note_context("doc/a", 2).is_none());
        assert_eq!(
            loaded.bookmark_context("doc/a", 4),
            Some(&MarkContext::new(None, Some("epub-anchor:only".into())))
        );
        assert_eq!(loaded.bookmark_context("doc/a", 1), Some(&note_ctx));
        assert!(loaded.bookmark_context("doc/a", 8).is_none());
        assert_eq!(loaded.notes("doc/a"), store.notes("doc/a"));
        assert_eq!(loaded.bookmarks("doc/a"), store.bookmarks("doc/a"));

        // A document with only context-less marks still omits the maps even
        // when another document in the same file has contexts.
        assert!(store.set_note("doc/b", 0, "Plain note"));
        store.set_bookmark("doc/b", 3, true);
        store.save().expect("save mixed documents");
        let raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let plain = &raw["documents"]["doc/b"];
        assert!(plain.get("note_contexts").is_none());
        assert!(plain.get("bookmark_contexts").is_none());
        assert!(raw["documents"]["doc/a"].get("note_contexts").is_some());
        assert_eq!(AnnotationStore::load_from(&path), store);
    }

    #[test]
    fn partial_context_objects_in_json_default_their_missing_fields() {
        let ctx: MarkContext =
            serde_json::from_str(r#"{"typography":{"family":"mono","size":22.0},"future":true}"#)
                .unwrap();
        assert_eq!(
            ctx,
            MarkContext::new(
                Some(SavedTypography {
                    family: "mono".into(),
                    size: 22.0,
                    ..SavedTypography::default()
                }),
                None
            )
        );
        let anchor_only: MarkContext =
            serde_json::from_str(r#"{"anchor":"opaque token with spaces and / punctuation"}"#)
                .unwrap();
        assert_eq!(
            anchor_only,
            MarkContext::new(
                None,
                Some("opaque token with spaces and / punctuation".into())
            )
        );
        let typography_only: MarkContext =
            serde_json::from_str(r#"{"typography":{"family":"sans","size":40.0,"line_spacing":2.0,"letter_spacing":1.0,"paragraph_spacing":8.0}}"#).unwrap();
        assert_eq!(
            typography_only,
            MarkContext::new(
                Some(SavedTypography {
                    family: "sans".into(),
                    size: 40.0,
                    line_spacing: 2.0,
                    letter_spacing: 1.0,
                    paragraph_spacing: 8.0
                }),
                None
            )
        );
        assert!(serde_json::from_str::<MarkContext>("{}")
            .unwrap()
            .is_empty());
        assert_eq!(MarkContext::default(), MarkContext::new(None, None));
    }

    #[test]
    fn note_contexts_are_attached_refreshed_preserved_and_cleared() {
        let mut store = AnnotationStore::default();
        let ctx_a = full_context();
        let ctx_b = MarkContext::new(None, Some("anchor-b".into()));

        // A context for a missing note is refused and never creates a document.
        assert!(!store.set_note_context("book", 0, &ctx_a));
        assert!(store.doc("book").is_none());
        assert!(store.note_context("book", 0).is_none());

        // Creating a note with context stores both; repeating is a no-op.
        assert!(store.set_note_with_context("book", 3, "First draft", &ctx_a));
        assert_eq!(store.note("book", 3), "First draft");
        assert_eq!(store.note_context("book", 3), Some(&ctx_a));
        assert!(!store.set_note_with_context("book", 3, "First draft", &ctx_a));

        // Exact text with edge whitespace and line breaks is kept verbatim
        // alongside the context.
        let exact = "  Line one\nLine two  \n";
        assert!(store.set_note_with_context("book", 4, exact, &ctx_a));
        assert_eq!(store.note("book", 4), exact);
        assert_eq!(store.note_context("book", 4), Some(&ctx_a));

        // Editing text through the context-less API keeps the saved context...
        assert!(store.set_note("book", 3, "First draft, edited"));
        assert_eq!(store.note_context("book", 3), Some(&ctx_a));
        assert!(!store.set_note("book", 3, "First draft, edited"));
        // ...and a brand-new note written that way has no context.
        assert!(store.set_note("book", 5, "No context here"));
        assert!(store.note_context("book", 5).is_none());

        // Refreshing the context is a change even when the text is unchanged.
        assert!(store.set_note_with_context("book", 3, "First draft, edited", &ctx_b));
        assert_eq!(store.note("book", 3), "First draft, edited");
        assert_eq!(store.note_context("book", 3), Some(&ctx_b));
        assert!(!store.set_note_with_context("book", 3, "First draft, edited", &ctx_b));
        // Changing text and context together is one reported change.
        assert!(store.set_note_with_context("book", 3, "Second draft", &ctx_a));
        assert_eq!(store.note("book", 3), "Second draft");
        assert_eq!(store.note_context("book", 3), Some(&ctx_a));

        // set_note_context updates only an existing note.
        let ctx_c = MarkContext::new(Some(SavedTypography::default()), None);
        assert!(store.set_note_context("book", 3, &ctx_c));
        assert_eq!(store.note_context("book", 3), Some(&ctx_c));
        assert!(!store.set_note_context("book", 3, &ctx_c));
        assert!(!store.set_note_context("book", 99, &ctx_a));
        assert!(!store.set_note_context("missing", 3, &ctx_a));
        assert!(store.doc("missing").is_none());

        // An empty context clears the saved context but keeps the note.
        assert!(store.set_note_context("book", 3, &MarkContext::default()));
        assert!(store.note_context("book", 3).is_none());
        assert_eq!(store.note("book", 3), "Second draft");
        assert!(!store.set_note_context("book", 3, &MarkContext::default()));
        // Passing an empty context to set_note_with_context clears it as well.
        assert!(store.set_note_with_context("book", 4, exact, &MarkContext::default()));
        assert!(store.note_context("book", 4).is_none());
        assert_eq!(store.note("book", 4), exact);
        assert!(store.note_context("book", 5).is_none());

        // Whitespace-only text removes note AND context in one call.
        assert!(store.set_note_with_context("book", 3, "   \n\t", &ctx_a));
        assert_eq!(store.note("book", 3), "");
        assert!(store.note_context("book", 3).is_none());
        assert!(
            !store.set_note_with_context("book", 3, "   ", &ctx_a),
            "nothing left to remove"
        );
        assert!(
            store.note_context("book", 3).is_none(),
            "a whitespace edit never creates a note or context"
        );
        // Removing through the plain API clears the context too.
        assert!(store.set_note("book", 5, "Now with a context"));
        assert!(store.set_note_context("book", 5, &ctx_a));
        assert_eq!(store.note_context("book", 5), Some(&ctx_a));
        assert!(store.set_note("book", 5, ""));
        assert!(store.note_context("book", 5).is_none());

        // Removing the last note drops the whole document entry and its contexts.
        assert!(store.set_note("book", 4, ""));
        assert!(store.doc("book").is_none());
        assert!(store.note_context("book", 4).is_none());
        assert!(!store.set_note_with_context("book", 4, "", &ctx_a));
    }

    #[test]
    fn bookmark_contexts_are_attached_refreshed_preserved_and_cleared() {
        let mut store = AnnotationStore::default();
        let ctx_a = full_context();
        let ctx_b = MarkContext::new(None, Some("anchor-b".into()));
        let anchor_only = MarkContext::new(None, Some("anchor-only".into()));

        // A context for a missing bookmark is refused and creates no document.
        assert!(!store.set_bookmark_context("book", 0, &ctx_a));
        assert!(store.bookmark_context("book", 0).is_none());
        assert!(store.doc("book").is_none());

        // Plain toggling still works exactly as before and stores no context.
        assert!(store.toggle_bookmark("book", 4));
        assert!(store.is_bookmarked("book", 4));
        assert!(store.bookmark_context("book", 4).is_none());

        // Context-aware toggle adds with context; toggling off removes both
        // the bookmark and its context.
        assert!(store.toggle_bookmark_with_context("book", 1, &ctx_a));
        assert!(store.is_bookmarked("book", 1));
        assert_eq!(store.bookmark_context("book", 1), Some(&ctx_a));

        // add_bookmark_with_context: new => true, identical repeat => false,
        // different context => true, empty context clears but keeps the mark.
        assert!(store.add_bookmark_with_context("book", 2, &ctx_b));
        assert!(store.is_bookmarked("book", 2));
        assert_eq!(store.bookmark_context("book", 2), Some(&ctx_b));
        assert!(!store.add_bookmark_with_context("book", 2, &ctx_b));
        assert!(store.add_bookmark_with_context("book", 2, &anchor_only));
        assert_eq!(store.bookmark_context("book", 2), Some(&anchor_only));
        assert!(store.add_bookmark_with_context("book", 2, &MarkContext::default()));
        assert!(store.is_bookmarked("book", 2));
        assert!(store.bookmark_context("book", 2).is_none());
        assert!(!store.add_bookmark_with_context("book", 2, &MarkContext::default()));

        // set_bookmark(true) on an existing bookmark preserves its context;
        // a new context-less bookmark simply has none.
        store.set_bookmark("book", 1, true);
        assert_eq!(store.bookmark_context("book", 1), Some(&ctx_a));
        store.set_bookmark("book", 7, true);
        assert!(store.is_bookmarked("book", 7));
        assert!(store.bookmark_context("book", 7).is_none());

        // set_bookmark_context updates only existing bookmarks.
        assert!(store.set_bookmark_context("book", 1, &anchor_only));
        assert_eq!(store.bookmark_context("book", 1), Some(&anchor_only));
        assert!(!store.set_bookmark_context("book", 1, &anchor_only));
        assert!(!store.set_bookmark_context("book", 6, &ctx_a));
        assert!(!store.is_bookmarked("book", 6));
        assert!(store.bookmark_context("book", 6).is_none());
        assert!(store.set_bookmark_context("book", 1, &MarkContext::default()));
        assert!(store.is_bookmarked("book", 1));
        assert!(store.bookmark_context("book", 1).is_none());
        assert!(!store.set_bookmark_context("book", 1, &MarkContext::default()));

        // Every removal path clears the context too.
        assert!(store.add_bookmark_with_context("book", 3, &ctx_a));
        assert!(!store.toggle_bookmark("book", 3));
        assert!(store.bookmark_context("book", 3).is_none());
        assert!(store.add_bookmark_with_context("book", 3, &ctx_a));
        assert!(!store.toggle_bookmark_with_context("book", 3, &ctx_a));
        assert!(store.bookmark_context("book", 3).is_none());
        assert!(store.add_bookmark_with_context("book", 3, &ctx_a));
        store.set_bookmark("book", 3, false);
        assert!(store.bookmark_context("book", 3).is_none());
        assert!(
            store.doc("book").is_some(),
            "note/bookmark on other pages keeps the document"
        );

        // A note and a bookmark on the same page keep independent contexts,
        // and removing one never touches the other.
        assert!(store.set_note_with_context("book", 1, "Note on a bookmarked page", &ctx_b));
        assert!(store.add_bookmark_with_context("book", 1, &ctx_a));
        assert_eq!(store.note_context("book", 1), Some(&ctx_b));
        assert_eq!(store.bookmark_context("book", 1), Some(&ctx_a));
        assert!(!store.toggle_bookmark("book", 1));
        assert!(!store.is_bookmarked("book", 1));
        assert!(store.bookmark_context("book", 1).is_none());
        assert_eq!(store.note("book", 1), "Note on a bookmarked page");
        assert_eq!(store.note_context("book", 1), Some(&ctx_b));
        assert!(
            store.note_context("book", 2).is_none(),
            "a bookmark's context is not a note context"
        );
        assert!(store.set_note("book", 1, ""));
        assert!(store.note_context("book", 1).is_none());

        // Removing the remaining marks drops the empty document and contexts.
        for page in [2, 4, 7] {
            store.set_bookmark("book", page, false);
        }
        assert!(store.doc("book").is_none());
        assert!(store.bookmark_context("book", 2).is_none());
        assert!(store.bookmarks("book").is_empty());
        assert!(store.notes("book").is_empty());
    }

    #[test]
    fn sanitize_drops_orphan_blank_and_unusable_contexts_but_keeps_valid_ones() {
        let dir = TempDir::new("context-sanitize");
        let path = dir.file("annotations.json");
        let good = MarkContext::new(Some(sans_typography()), Some("anchor:good".into()));
        let json = r#"{
            "version": 0,
            "future_field": true,
            "documents": {
                "keep": {
                    "notes": {"1": "Keep me", "2": "  ", "3": "Valid note with bad typography", "4": "blank anchor"},
                    "bookmarks": [1, 5],
                    "note_contexts": {
                        "1": {"typography": {"family": "sans", "size": 38.0, "line_spacing": 1.8, "letter_spacing": 0.6, "paragraph_spacing": 10.0}, "anchor": "anchor:good"},
                        "2": {"typography": {"family": "serif", "size": 30.0, "line_spacing": 1.42, "letter_spacing": 0.0, "paragraph_spacing": 4.0}},
                        "3": {"typography": {"family": "", "size": 30.0}},
                        "4": {"anchor": "   ", "typography": {"family": "serif", "size": 30.0, "line_spacing": 1.42, "letter_spacing": 0.0, "paragraph_spacing": 4.0}},
                        "6": {"anchor": "orphan: no note on this page"},
                        "7": {}
                    },
                    "bookmark_contexts": {
                        "1": {"anchor": "anchor:good"},
                        "5": {},
                        "9": {"typography": {"family": "mono", "size": 20.0, "line_spacing": 1.2, "letter_spacing": 0.0, "paragraph_spacing": 2.0}}
                    },
                    "unknown": {"ignored": true}
                },
                "only-orphan-contexts": {
                    "notes": {},
                    "bookmarks": [],
                    "note_contexts": {"0": {"anchor": "no note here"}},
                    "bookmark_contexts": {"0": {"anchor": "no bookmark here"}}
                }
            }
        }"#;
        fs::write(&path, json).unwrap();
        let store = AnnotationStore::load_from(&path);
        assert_eq!(store.version, 1, "zero version is repaired");
        assert!(
            store.doc("only-orphan-contexts").is_none(),
            "a document with only orphan contexts is dropped"
        );
        let doc = store
            .doc("keep")
            .expect("document with real marks survives");
        assert_eq!(
            doc.notes.keys().copied().collect::<Vec<_>>(),
            vec![1, 3, 4],
            "only the whitespace-only note on page 2 is dropped"
        );
        assert_eq!(
            doc.bookmarks.iter().copied().collect::<Vec<_>>(),
            vec![1, 5]
        );
        assert_eq!(
            doc.note_contexts.len(),
            2,
            "only notes 1 and 4 keep a context: {:?}",
            doc.note_contexts
        );
        assert_eq!(
            doc.bookmark_contexts.len(),
            1,
            "only bookmark 1 keeps a context: {:?}",
            doc.bookmark_contexts
        );
        assert_eq!(store.note("keep", 1), "Keep me", "note text stays exact");
        assert_eq!(store.note("keep", 3), "Valid note with bad typography");
        assert_eq!(store.note_context("keep", 1), Some(&good));
        assert!(
            store.note_context("keep", 2).is_none(),
            "context of a whitespace-only note is dropped"
        );
        assert!(
            store.note_context("keep", 3).is_none(),
            "blank family makes typography unusable; the note stays"
        );
        assert_eq!(
            store.note_context("keep", 4),
            Some(&MarkContext::new(Some(SavedTypography::default()), None)),
            "a blank anchor is dropped while valid typography survives"
        );
        assert!(
            store.note_context("keep", 6).is_none(),
            "orphan note context is dropped"
        );
        assert!(
            store.note_context("keep", 7).is_none(),
            "empty note context is dropped"
        );
        assert_eq!(
            store.bookmark_context("keep", 1),
            Some(&MarkContext::new(None, Some("anchor:good".into())))
        );
        assert!(
            store.bookmark_context("keep", 5).is_none(),
            "empty bookmark context is dropped"
        );
        assert!(
            store.bookmark_context("keep", 9).is_none(),
            "orphan bookmark context is dropped"
        );

        // What reaches disk is the repaired shape.
        store.save_to(&path).expect("save sanitized store");
        let raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["version"], 1);
        assert!(raw["documents"].get("only-orphan-contexts").is_none());
        let saved_doc = &raw["documents"]["keep"];
        assert!(saved_doc["note_contexts"].get("2").is_none());
        assert!(saved_doc["note_contexts"].get("3").is_none());
        assert!(saved_doc["note_contexts"].get("6").is_none());
        assert!(saved_doc["note_contexts"].get("7").is_none());
        assert!(saved_doc["note_contexts"]["1"]["typography"].is_object());
        assert_eq!(
            saved_doc["note_contexts"]["4"]["typography"]["family"],
            "serif"
        );
        assert!(saved_doc["note_contexts"]["4"].get("anchor").is_none());
        assert!(saved_doc["bookmark_contexts"].get("5").is_none());
        assert!(saved_doc["bookmark_contexts"].get("9").is_none());
        assert_eq!(AnnotationStore::load_from(&path), store);

        // Hand-mutated or bypassed stores are repaired on save as well: values
        // JSON cannot represent (NaN/Infinity) never poison the whole file.
        let mut dirty = AnnotationStore::load_from(&path);
        assert!(dirty.set_note_with_context(
            "raw",
            0,
            "NaN typography is dropped but the anchor stays",
            &MarkContext::new(
                Some(SavedTypography {
                    size: f32::NAN,
                    ..SavedTypography::default()
                }),
                Some("anchor:nan".into())
            )
        ));
        assert_eq!(
            dirty.note_context("raw", 0),
            Some(&MarkContext::new(None, Some("anchor:nan".into()))),
            "invalid typography is dropped at insertion time"
        );
        assert!(dirty.add_bookmark_with_context(
            "raw",
            0,
            &MarkContext::new(
                Some(SavedTypography {
                    line_spacing: f32::INFINITY,
                    ..SavedTypography::default()
                }),
                None
            )
        ));
        assert!(dirty.bookmark_context("raw", 0).is_none());

        let raw_doc = dirty.documents.get_mut("raw").unwrap();
        raw_doc.note_contexts.insert(
            0,
            MarkContext::new(
                Some(SavedTypography {
                    size: f32::NAN,
                    ..SavedTypography::default()
                }),
                Some("hand".into()),
            ),
        );
        raw_doc.note_contexts.insert(5, good.clone());
        raw_doc.bookmark_contexts.insert(
            0,
            MarkContext::new(
                Some(SavedTypography {
                    family: "  ".into(),
                    ..SavedTypography::default()
                }),
                None,
            ),
        );
        dirty.save().expect("save hand-mutated store");
        let reread = AnnotationStore::load_from(&path);
        assert_eq!(reread.note("keep", 1), "Keep me");
        assert_eq!(
            reread.note("raw", 0),
            "NaN typography is dropped but the anchor stays"
        );
        assert_eq!(
            reread.note_context("raw", 0),
            Some(&MarkContext::new(None, Some("hand".into())))
        );
        assert!(reread.note_context("raw", 5).is_none());
        assert!(reread.bookmark_context("raw", 0).is_none());
        assert_eq!(reread.bookmarks("raw"), vec![0]);
    }

    fn epub_highlight(start: u32, end: u32) -> HighlightAnchor {
        HighlightAnchor::Epub(EpubHighlightRange {
            start_word: start,
            start_offset: 0,
            end_word: end,
            end_offset: 1,
        })
    }

    #[test]
    fn highlights_are_recolourable_removable_and_roundtrip_without_touching_other_marks() {
        let dir = TempDir::new("highlights");
        let path = dir.file("annotations.json");
        let mut store = AnnotationStore::load_from(&path);
        assert!(store.highlights("book").is_empty());
        assert!(store.set_note("book", 1, "Keep this note"));
        assert!(store.toggle_bookmark("book", 2));

        let (amber_id, changed) = store.add_highlight("book", epub_highlight(3, 5), [255, 196, 0]);
        assert!(changed);
        assert!(amber_id >= 1);
        let (green_id, changed) = store.add_highlight("book", epub_highlight(8, 9), [42, 190, 120]);
        assert!(changed);
        assert_ne!(amber_id, green_id);

        // Drawing over the same anchor recolours it; it never stacks a duplicate.
        let (same_id, changed) = store.add_highlight("book", epub_highlight(3, 5), [255, 120, 190]);
        assert_eq!(same_id, amber_id);
        assert!(changed);
        assert_eq!(store.highlights("book").len(), 2);
        assert_eq!(store.highlights("book")[0].color, [255, 120, 190]);
        let (_, changed) = store.add_highlight("book", epub_highlight(3, 5), [255, 120, 190]);
        assert!(!changed, "same range and colour is already stored");

        // Partial overlaps remain independent highlights.
        let (overlap_id, _) = store.add_highlight("book", epub_highlight(4, 7), [80, 150, 255]);
        assert_ne!(overlap_id, amber_id);
        assert_eq!(store.highlights("book").len(), 3);
        assert!(store.recolor_highlight("book", green_id, [20, 20, 220]));
        assert!(!store.recolor_highlight("book", green_id, [20, 20, 220]));
        assert!(!store.recolor_highlight("book", 9999, [0, 0, 0]));

        store.save_to(&path).unwrap();
        let loaded = AnnotationStore::load_from(&path);
        assert_eq!(loaded, store);
        assert_eq!(loaded.note("book", 1), "Keep this note");
        assert!(loaded.is_bookmarked("book", 2));
        assert_eq!(loaded.highlights("book").len(), 3);
        let raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            raw["documents"]["book"]["highlights"][0]["anchor"]["kind"],
            "epub"
        );
        assert_eq!(
            raw["documents"]["book"]["highlights"][0]["color"],
            serde_json::json!([255, 120, 190])
        );

        assert!(store.remove_highlight("book", overlap_id));
        assert!(!store.remove_highlight("book", overlap_id));
        assert_eq!(store.highlights("book").len(), 2);
        // Removing highlights never damages notes/bookmarks on the same document.
        store.remove_highlight("book", amber_id);
        store.remove_highlight("book", green_id);
        assert!(store.highlights("book").is_empty());
        assert!(store.doc("book").is_some());
        assert_eq!(store.note("book", 1), "Keep this note");
        assert!(store.is_bookmarked("book", 2));

        let (solo, _) = store.add_highlight("only-highlight", epub_highlight(0, 1), [1, 2, 3]);
        assert!(store.doc("only-highlight").is_some());
        assert!(store.remove_highlight("only-highlight", solo));
        assert!(
            store.doc("only-highlight").is_none(),
            "last mark removes the empty document entry"
        );
    }

    #[test]
    fn highlight_persistence_is_additive_tolerant_and_sanitizes_pdf_rects() {
        let dir = TempDir::new("highlight-sanitize");
        let path = dir.file("annotations.json");
        // A legacy file has no `highlights`; old notes remain intact.
        fs::write(
            &path,
            r#"{"version":1,"documents":{"old":{"notes":{"0":"Still here"}}}}"#,
        )
        .unwrap();
        let legacy = AnnotationStore::load_from(&path);
        assert_eq!(legacy.note("old", 0), "Still here");
        assert!(legacy.highlights("old").is_empty());

        let mut store = AnnotationStore::default();
        let pdf_anchor = HighlightAnchor::Pdf {
            rects: vec![
                PdfHighlightRect {
                    page: 0,
                    x0: 0.1,
                    y0: 0.2,
                    x1: 0.5,
                    y1: 0.25,
                },
                PdfHighlightRect {
                    page: 1,
                    x0: 0.15,
                    y0: 0.4,
                    x1: 0.85,
                    y1: 0.45,
                },
            ],
        };
        let (id, changed) = store.add_highlight("pdf", pdf_anchor.clone(), [255, 230, 80]);
        assert!(changed && id >= 1);
        // Non-finite or wrong-scale rectangles and empty ranges are rejected.
        let bad = HighlightAnchor::Pdf {
            rects: vec![PdfHighlightRect {
                page: 0,
                x0: f32::NAN,
                y0: 0.0,
                x1: 1.0,
                y1: 1.0,
            }],
        };
        assert_eq!(store.add_highlight("pdf", bad, [255, 255, 255]), (0, false));
        let wrong_scale = HighlightAnchor::Pdf {
            rects: vec![PdfHighlightRect {
                page: 0,
                x0: 72.0,
                y0: 80.0,
                x1: 300.0,
                y1: 96.0,
            }],
        };
        assert_eq!(
            store.add_highlight("pdf", wrong_scale, [255, 255, 255]),
            (0, false)
        );
        let empty_range = HighlightAnchor::Epub(EpubHighlightRange {
            start_word: 5,
            start_offset: 2,
            end_word: 5,
            end_offset: 2,
        });
        assert_eq!(
            store.add_highlight("pdf", empty_range, [255, 255, 255]),
            (0, false)
        );
        let mut hand = AnnotationStore::default();
        hand.documents.insert(
            "pdf".into(),
            DocAnnotations {
                highlights: vec![
                    Highlight {
                        id: 0,
                        color: [10, 20, 30],
                        anchor: HighlightAnchor::Pdf {
                            rects: vec![
                                PdfHighlightRect {
                                    page: 0,
                                    x0: -0.2,
                                    y0: 0.2,
                                    x1: 1.3,
                                    y1: 0.4,
                                },
                                PdfHighlightRect {
                                    page: 0,
                                    x0: 0.5,
                                    y0: 0.3,
                                    x1: 0.5,
                                    y1: 0.4,
                                },
                            ],
                        },
                    },
                    Highlight {
                        id: 0,
                        color: [1, 2, 3],
                        anchor: epub_highlight(1, 2),
                    },
                    Highlight {
                        id: 0,
                        color: [4, 5, 6],
                        anchor: HighlightAnchor::Epub(EpubHighlightRange {
                            start_word: 2,
                            start_offset: 1,
                            end_word: 2,
                            end_offset: 1,
                        }),
                    },
                ]
                .into(),
                ..DocAnnotations::default()
            },
        );
        let encoded = serde_json::to_vec(&hand).unwrap();
        fs::write(&path, encoded).unwrap();
        let repaired = AnnotationStore::load_from(&path);
        let hs = repaired.highlights("pdf");
        assert_eq!(
            hs.len(),
            1,
            "zero-length range and out-of-bounds/degenerate PDF anchors dropped"
        );
        assert_eq!(hs[0].id, 1, "zero/duplicate ids repaired uniquely");
        assert_eq!(hs[0].anchor, epub_highlight(1, 2));
        assert_eq!(
            store.highlights("pdf"),
            &[Highlight {
                id,
                color: [255, 230, 80],
                anchor: pdf_anchor
            }]
        );
        // Save/load is stable and an empty highlights list leaves no clutter in JSON.
        let dump = serde_json::to_value(DocAnnotations::default()).unwrap();
        assert!(dump.get("highlights").is_none());
    }

    #[test]
    fn unknown_or_damaged_highlight_entries_never_hide_notes_or_bookmarks() {
        let dir = TempDir::new("highlight-forward-tolerant");
        let path = dir.file("annotations.json");
        let json = r#"{
            "version": 1,
            "documents": {
                "book": {
                    "notes": {"0": "Keep my notes"},
                    "bookmarks": [2],
                    "highlights": [
                        {"id": 4, "color": [12, 34, 56], "anchor": {"kind": "epub", "start_word": 3, "start_offset": 0, "end_word": 4, "end_offset": 0}},
                        {"id": 7, "color": [1, 2, 3], "anchor": {"kind": "handwriting", "strokes": [[1,2,3]]}},
                        {"id": "not-a-number", "color": "pink"},
                        17,
                        {"id": 6, "color": [90, 80, 70], "anchor": {"kind": "pdf", "rects": [{"page": 3, "x0": 0.1, "y0": 0.2, "x1": 0.6, "y1": 0.25}]}}
                    ]
                },
                "wrong-shape": {"notes": {"1": "Still loaded"}, "highlights": "not-an-array"}
            }
        }"#;
        fs::write(&path, json).unwrap();
        let mut store = AnnotationStore::load_from(&path);
        assert_eq!(store.note("book", 0), "Keep my notes");
        assert_eq!(store.bookmarks("book"), vec![2]);
        assert_eq!(store.note("wrong-shape", 1), "Still loaded");
        assert!(store.highlights("wrong-shape").is_empty());
        let hs = store.highlights("book").to_vec();
        assert_eq!(hs.len(), 2);
        assert_eq!(hs[0].id, 4);
        assert_eq!(hs[1].id, 6);
        // Saving keeps good known entries and round-trips future/unknown
        // entries verbatim, even when the user adds another note meanwhile.
        assert!(store.set_note("book", 1, "A new note from an older build"));
        store.save_to(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let raw_highlights = saved["documents"]["book"]["highlights"]
            .as_array()
            .expect("highlights remain an array");
        assert_eq!(
            raw_highlights.len(),
            5,
            "2 known + 3 unknown entries round-tripped"
        );
        assert!(
            raw_highlights
                .iter()
                .any(|h| h["anchor"]["kind"] == "handwriting" && h["id"] == 7),
            "future handwriting highlight preserved verbatim"
        );
        assert!(
            raw_highlights.iter().any(|h| h["color"] == "pink"),
            "malformed entry from another writer is not silently deleted"
        );
        let again = AnnotationStore::load_from(&path);
        assert_eq!(again.highlights("book"), hs.as_slice());
        assert_eq!(again.note("book", 0), "Keep my notes");
        assert_eq!(again.note("book", 1), "A new note from an older build");

        // Allocating a new known mark must skip ids reserved by unknown entries
        // (the preserved handwriting mark already uses id 7, while known ids are
        // 4 and 6), and saving must keep every numeric id unique.
        let mut future = again;
        let (id, changed) = future.add_highlight("book", epub_highlight(20, 21), [9, 8, 7]);
        assert!(changed);
        assert_eq!(
            id, 8,
            "new highlight id skips both known and preserved-unknown ids"
        );
        future.save_to(&path).unwrap();
        let resaved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let mut ids: Vec<u64> = resaved["documents"]["book"]["highlights"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|h| h.get("id").and_then(|v| v.as_u64()))
            .collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            vec![4, 6, 7, 8],
            "known and future highlight ids stay unique after allocation"
        );
    }
}
