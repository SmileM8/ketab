//! Optional personal library: catalogue, categories, progress, portable
//! export/import and a small on-disk cover cache.
//!
//! This module is pure backend code (no egui). It is only touched by the app
//! when the user has explicitly opted into the library, so people who just
//! want to open a file never pay for it.
//!
//! Storage layout under the data directory (`%APPDATA%\Ketab` on Windows):
//! * `library.json` — pretty-printed, versioned, tolerant of missing fields.
//! * `covers/<id>.png` — small 240x360 cover thumbnails generated lazily.
//!
//! The library never modifies or deletes the user's book files. Removing a
//! book only drops its catalogue entry and cached thumbnail.

// The backend exposes a few operations used by tests and kept as a stable
// catalogue API (single-book add, rename category, direct cover helpers).
#![allow(dead_code)]

use crate::book::Document;
use crate::settings;
use crate::util::natural_cmp;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Version of the on-disk `library.json` layout.
pub const LIBRARY_VERSION: u32 = 1;
/// Identifier stored in the `format` field of exported library files.
pub const EXPORT_FORMAT: &str = "ketab-library";
/// Version of the export envelope understood by [`Library::import_from`].
pub const EXPORT_VERSION: u32 = 1;
/// Maximum category name length, in Unicode scalar values.
pub const MAX_CATEGORY_CHARS: usize = 60;
/// Width of cached cover thumbnails in pixels.
pub const COVER_W: u32 = 240;
/// Height of cached cover thumbnails in pixels.
pub const COVER_H: u32 = 360;

/// Largest cached/embedded cover PNG we are willing to read or write.
pub const MAX_COVER_BYTES: usize = 4 * 1024 * 1024;
/// Largest cover edge accepted from an imported library.
const MAX_COVER_EDGE: u32 = 2048;
const MAX_LIBRARY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_IMPORT_BYTES: u64 = 64 * 1024 * 1024;
const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const UNKNOWN_AUTHOR: &str = "Unknown author";

/// Seconds since the Unix epoch (0 if the clock is before 1970).
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Data model
// ---------------------------------------------------------------------------

/// One catalogued book. All fields default cleanly so hand-edited or
/// older/newer files still load.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryBook {
    /// Deterministic id derived from the canonical path (FNV-1a hex).
    pub id: String,
    /// Canonical path of the book file. Never written to by the library.
    pub path: PathBuf,
    pub title: String,
    /// Empty when the document carries no author metadata.
    pub author: String,
    /// `Document::kind().label()` — "EPUB", "PDF", "comic", "image", ...
    pub kind: String,
    /// Normalised category names (subset of `LibraryData::categories`).
    pub categories: Vec<String>,
    pub favorite: bool,
    /// Explicit "Read shelf" membership. It is `true` only after the user
    /// chooses "Add to Read" from a library card's right-click menu; reading
    /// progress (opening a book, reaching the last page) never changes it.
    pub read: bool,
    /// Soft-deleted books are kept out of every view except `Deleted`.
    pub deleted: bool,
    pub added_at: u64,
    pub last_read_at: Option<u64>,
    pub progress_page: usize,
    pub progress_total: usize,
}

impl Default for LibraryBook {
    fn default() -> Self {
        Self {
            id: String::new(),
            path: PathBuf::new(),
            title: String::new(),
            author: String::new(),
            kind: String::new(),
            categories: Vec::new(),
            favorite: false,
            read: false,
            deleted: false,
            added_at: 0,
            last_read_at: None,
            progress_page: 0,
            progress_total: 0,
        }
    }
}

impl LibraryBook {
    /// Author suitable for display: metadata or a lighter fallback.
    pub fn author_display(&self) -> &str {
        let author = self.author.trim();
        if author.is_empty() {
            UNKNOWN_AUTHOR
        } else {
            author
        }
    }

    /// Reading progress in `0.0..=1.0`.
    pub fn progress_fraction(&self) -> f32 {
        if self.progress_total == 0 {
            0.0
        } else {
            ((self
                .progress_page
                .min(self.progress_total.saturating_sub(1))
                + 1) as f32
                / self.progress_total as f32)
                .clamp(0.0, 1.0)
        }
    }

    /// True when every whitespace-separated, lower-cased token in `tokens`
    /// occurs in the title or the author.
    pub fn matches_tokens(&self, tokens: &[String]) -> bool {
        if tokens.is_empty() {
            return true;
        }
        let title = self.title.to_lowercase();
        let author = self.author.to_lowercase();
        tokens
            .iter()
            .all(|t| title.contains(t.as_str()) || author.contains(t.as_str()))
    }
}

/// Complete persisted library state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryData {
    pub version: u32,
    pub categories: Vec<String>,
    pub books: Vec<LibraryBook>,
}

impl Default for LibraryData {
    fn default() -> Self {
        Self {
            version: LIBRARY_VERSION,
            categories: Vec::new(),
            books: Vec::new(),
        }
    }
}

impl LibraryData {
    /// Repair invariants in place: valid unique categories and ids, one record
    /// per canonical path, no dangling category memberships, sane progress.
    pub fn sanitize(&mut self) {
        self.sanitize_inner();
    }

    fn sanitize_inner(&mut self) -> bool {
        let before = self.clone();
        if self.version == 0 {
            self.version = LIBRARY_VERSION;
        }

        // --- Categories: normalise, drop invalid, dedupe case-insensitively.
        let mut seen_cats: HashSet<String> = HashSet::new();
        let mut cats: Vec<String> = Vec::with_capacity(self.categories.len());
        for raw in self.categories.drain(..) {
            if let Ok(clean) = normalize_category(&raw) {
                if seen_cats.insert(clean.to_lowercase()) {
                    cats.push(clean);
                }
            }
        }
        self.categories = cats;
        let cat_lookup: HashMap<String, String> = self
            .categories
            .iter()
            .map(|c| (c.to_lowercase(), c.clone()))
            .collect();

        // --- Books: drop empty paths, dedupe paths/ids, fix dangling fields.
        let old_books = std::mem::take(&mut self.books);
        let mut books: Vec<LibraryBook> = Vec::with_capacity(old_books.len());
        let mut used_ids: HashSet<String> = HashSet::new();
        let mut used_paths: HashSet<String> = HashSet::new();
        for mut book in old_books {
            if book.path.as_os_str().is_empty() || book.path.to_string_lossy().trim().is_empty() {
                continue;
            }
            let key = path_key(&book.path);
            if !used_paths.insert(key.clone()) {
                // Same file listed twice: keep the first record.
                continue;
            }
            book.title = collapse_text(&book.title);
            if book.title.is_empty() {
                book.title = fallback_title(&book.path);
            }
            book.author = collapse_text(&book.author);
            book.kind = book.kind.trim().to_string();

            book.id = book.id.trim().to_string();
            if !valid_id(&book.id) || used_ids.contains(&book.id) {
                let derived = id_for_key(&key);
                let mut candidate = derived.clone();
                let mut n = 2usize;
                while used_ids.contains(&candidate) {
                    candidate = format!("{derived}-{n}");
                    n += 1;
                }
                book.id = candidate;
            }
            used_ids.insert(book.id.clone());

            let mut seen_book_cats: HashSet<String> = HashSet::new();
            let mut book_cats: Vec<String> = Vec::new();
            for raw in book.categories.drain(..) {
                let lookup = raw.trim().to_lowercase();
                if let Some(canon) = cat_lookup.get(&lookup) {
                    if seen_book_cats.insert(lookup) {
                        book_cats.push(canon.clone());
                    }
                }
            }
            book.categories = book_cats;

            if book.progress_total == 0 {
                book.progress_page = 0;
            } else if book.progress_page >= book.progress_total {
                book.progress_page = book.progress_total - 1;
            }
            if book.last_read_at == Some(0) {
                book.last_read_at = None;
            }
            books.push(book);
        }
        self.books = books;
        *self != before
    }

    /// Case-insensitive category lookup; returns the stored spelling.
    pub fn canonical_category(&self, name: &str) -> Option<&str> {
        let key = name.trim().to_lowercase();
        self.categories
            .iter()
            .find(|c| c.to_lowercase() == key)
            .map(|c| c.as_str())
    }

    /// True when a category with this name exists (case-insensitive).
    pub fn has_category(&self, name: &str) -> bool {
        self.canonical_category(name).is_some()
    }
}

/// Sidebar views. `Category` holds the stored (original-case) category name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum LibraryFilter {
    #[default]
    All,
    RecentlyRead,
    Favorites,
    Category(String),
    Read,
    Deleted,
}

impl LibraryFilter {
    /// Human-readable view name (the category name for `Category`).
    #[allow(dead_code)]
    pub fn label(&self) -> &str {
        match self {
            LibraryFilter::All => "All",
            LibraryFilter::RecentlyRead => "Recently Read",
            LibraryFilter::Favorites => "Favorites",
            LibraryFilter::Category(name) => name.as_str(),
            LibraryFilter::Read => "Read",
            LibraryFilter::Deleted => "Deleted",
        }
    }

    /// True for the `Category(_)` variant.
    #[allow(dead_code)]
    pub fn is_category(&self) -> bool {
        matches!(self, LibraryFilter::Category(_))
    }
}

/// Result of a successful [`Library::export_to`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportReport {
    pub books: usize,
    /// Number of covers embedded in the export.
    pub covers: usize,
    pub bytes: usize,
}

/// Result of a successful [`Library::import_from`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Books that were not in this library before.
    pub added: usize,
    /// Imported books that matched an existing record (by id or path).
    pub merged: usize,
    /// Embedded covers written to the local cache.
    pub covers_written: usize,
    pub categories_added: usize,
}

// ---------------------------------------------------------------------------
// Library (persistence + mutations)
// ---------------------------------------------------------------------------

/// In-memory library bound to one data directory.
pub struct Library {
    pub data: LibraryData,
    pub data_dir: PathBuf,
    dirty: Cell<bool>,
}

impl Library {
    /// Load from the configured application data directory.
    #[allow(dead_code)]
    pub fn load() -> Self {
        Self::load_from(&settings::data_dir())
    }

    /// Load from a specific data directory. A missing, unreadable, oversized
    /// or corrupt `library.json` yields an empty library instead of failing;
    /// a corrupt file is copied to `library.corrupt.json` (best effort) so the
    /// original bytes stay recoverable until the next save.
    pub fn load_from(data_dir: &Path) -> Self {
        let mut lib = Self {
            data: LibraryData::default(),
            data_dir: data_dir.to_path_buf(),
            dirty: Cell::new(false),
        };
        let path = data_dir.join("library.json");
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => return lib, // missing (or inaccessible): empty, clean
        };
        if meta.len() > MAX_LIBRARY_BYTES {
            backup_corrupt(&path, data_dir);
            lib.dirty.set(true);
            return lib;
        }
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => return lib,
        };
        match serde_json::from_slice::<LibraryData>(&bytes) {
            Ok(mut data) => {
                // `sanitize_inner` reports whether anything had to change.
                let changed = data.sanitize_inner();
                if changed {
                    lib.dirty.set(true);
                }
                lib.data = data;
            }
            Err(_) => {
                backup_corrupt(&path, data_dir);
                lib.dirty.set(true);
            }
        }
        lib
    }

    /// Absolute path of `library.json` inside this library's data directory.
    pub fn library_file(&self) -> PathBuf {
        self.data_dir.join("library.json")
    }

    /// True when the in-memory state differs from what was last saved/loaded
    /// (mutations, repairs, or a recovered corrupt file).
    pub fn is_dirty(&self) -> bool {
        self.dirty.get()
    }

    /// Atomically persist `library.json` as pretty-printed JSON.
    pub fn save(&self) -> Result<(), String> {
        let mut data = self.data.clone();
        data.sanitize();
        let mut bytes =
            serde_json::to_vec_pretty(&data).map_err(|e| format!("cannot encode library: {e}"))?;
        bytes.push(b'\n');
        settings::atomic_write(&self.library_file(), &bytes)?;
        self.dirty.set(false);
        Ok(())
    }

    // ----- books -----------------------------------------------------------

    /// Add a book file. The path is canonicalised and de-duplicated; adding a
    /// soft-deleted book again restores it. Returns the book id.
    ///
    /// Non-existent, unreadable, folder or unsupported/corrupt inputs return
    /// a user-readable error and leave the library untouched.
    pub fn add_book(&mut self, path: &Path) -> Result<String, String> {
        let (id, _) = self.add_book_inner(path)?;
        Ok(id)
    }

    /// Add several files. Returns `(added_or_restored, errors)`; already
    /// present (non-deleted) books are ignored silently, not counted.
    pub fn add_books(&mut self, paths: &[PathBuf]) -> (usize, Vec<String>) {
        self.add_books_inner(paths, None)
    }

    /// Add several files like [`Library::add_books`], and also file every
    /// valid selected book into `category` (a custom shelf). This keeps the
    /// books on the shelf the user is currently viewing: new and restored
    /// books receive the membership, and an already-present book picked from
    /// a category is added to that category without being duplicated or
    /// counted as a new addition. Existing categories are kept in order and a
    /// book already on the shelf is unchanged. Unknown categories are ignored,
    /// so the books still land in the library (and therefore in `All`).
    pub fn add_books_to_category(
        &mut self,
        paths: &[PathBuf],
        category: &str,
    ) -> (usize, Vec<String>) {
        self.add_books_inner(paths, Some(category))
    }

    fn add_books_inner(
        &mut self,
        paths: &[PathBuf],
        category: Option<&str>,
    ) -> (usize, Vec<String>) {
        // Resolve the canonical stored spelling before mutating so case-only
        // differences and a just-deleted category can never add a dangling
        // or differently-cased membership.
        let target =
            category.and_then(|name| self.data.canonical_category(name).map(str::to_owned));
        let mut changed = 0usize;
        let mut errors = Vec::new();
        for path in paths {
            match self.add_book_inner(path) {
                Ok((id, outcome)) => {
                    if matches!(outcome, AddOutcome::Added | AddOutcome::Restored) {
                        changed += 1;
                    }
                    if let Some(category) = target.as_deref() {
                        self.set_book_category(&id, category, true);
                    }
                }
                Err(e) => errors.push(e),
            }
        }
        (changed, errors)
    }

    fn add_book_inner(&mut self, path: &Path) -> Result<(String, AddOutcome), String> {
        let shown = display_path(path);
        let meta = std::fs::metadata(path).map_err(|_| format!("File not found: {shown}"))?;
        if meta.is_dir() {
            return Err(format!(
                "“{shown}” is a folder. Choose a book file instead."
            ));
        }
        if !meta.is_file() {
            return Err(format!("“{shown}” is not a readable file."));
        }
        let canon =
            std::fs::canonicalize(path).map_err(|e| format!("Cannot access “{shown}”: {e}"))?;
        let key = path_key(&canon);

        // De-duplicate by canonical path (and by the deterministic id as a
        // second guard). Re-adding a soft-deleted book restores it.
        if let Some(idx) = self
            .data
            .books
            .iter()
            .position(|b| path_key(&b.path) == key || b.id == id_for_key(&key))
        {
            let was_deleted = self.data.books[idx].deleted;
            if was_deleted {
                self.data.books[idx].deleted = false;
                self.dirty.set(true);
            }
            return Ok((
                self.data.books[idx].id.clone(),
                if was_deleted {
                    AddOutcome::Restored
                } else {
                    AddOutcome::Existing
                },
            ));
        }

        let name = crate::util::file_name(&canon);
        let doc = Document::open(&canon).map_err(|e| format!("Cannot open “{name}”: {e}"))?;
        let title = {
            let t = collapse_text(&doc.title);
            if t.is_empty() {
                fallback_title(&canon)
            } else {
                t
            }
        };
        let author = doc.author.as_deref().map(collapse_text).unwrap_or_default();
        let kind = doc.kind.label().to_string();
        drop(doc);

        let derived = id_for_key(&key);
        let mut id = derived.clone();
        let mut n = 2usize;
        while self.data.books.iter().any(|b| b.id == id) {
            id = format!("{derived}-{n}");
            n += 1;
        }
        self.data.books.push(LibraryBook {
            id: id.clone(),
            path: canon,
            title,
            author,
            kind,
            categories: Vec::new(),
            favorite: false,
            read: false,
            deleted: false,
            added_at: now_secs(),
            last_read_at: None,
            progress_page: 0,
            progress_total: 0,
        });
        self.dirty.set(true);
        Ok((id, AddOutcome::Added))
    }

    /// Find a book by its path (canonicalised and case-insensitive on Windows).
    pub fn find_by_path(&self, path: &Path) -> Option<&LibraryBook> {
        let key = path_key(path);
        self.data
            .books
            .iter()
            .find(|b| b.id == id_for_key(&key) || path_key(&b.path) == key)
    }

    /// Mutable access by id.
    pub fn find_mut(&mut self, id: &str) -> Option<&mut LibraryBook> {
        self.data.books.iter_mut().find(|b| b.id == id)
    }

    /// Immutable access by id.
    pub fn find(&self, id: &str) -> Option<&LibraryBook> {
        self.data.books.iter().find(|b| b.id == id)
    }

    /// Record that a book was opened/read up to `page` of `total` pages.
    /// Updates only the last-read time (`last_read_at`) and reading progress
    /// (`progress_page`, `progress_total`), and marks the library dirty.
    ///
    /// Reaching the last page never changes [`LibraryBook::read`]: reading
    /// progress and Read-shelf membership are independent. Only an explicit
    /// [`Library::set_read`] (the right-click "Add to Read" / "Remove from
    /// Read" action) adds a book to Read or removes it.
    pub fn mark_opened(&mut self, id: &str, page: usize, total: usize) -> bool {
        let Some(book) = self.data.books.iter_mut().find(|b| b.id == id) else {
            return false;
        };
        book.last_read_at = Some(now_secs());
        book.progress_page = page;
        book.progress_total = total;
        self.dirty.set(true);
        true
    }

    /// Flip the favorite flag; returns the new state.
    pub fn toggle_favorite(&mut self, id: &str) -> Option<bool> {
        let book = self.data.books.iter_mut().find(|b| b.id == id)?;
        book.favorite = !book.favorite;
        let state = book.favorite;
        self.dirty.set(true);
        Some(state)
    }

    /// Explicitly add a book to Read (`true`) or remove it (`false`). This is
    /// the only operation that turns the read flag on/off during normal use
    /// (imports merely preserve explicit flags already stored in a library
    /// export). It never touches reading progress and returns true, marking
    /// the library dirty, only when the flag actually changed.
    pub fn set_read(&mut self, id: &str, read: bool) -> bool {
        let Some(book) = self.data.books.iter_mut().find(|b| b.id == id) else {
            return false;
        };
        if book.read != read {
            book.read = read;
            self.dirty.set(true);
            return true;
        }
        false
    }

    /// Move a book to the Deleted view. The file and metadata are untouched.
    pub fn soft_delete(&mut self, id: &str) -> bool {
        let Some(book) = self.data.books.iter_mut().find(|b| b.id == id) else {
            return false;
        };
        if !book.deleted {
            book.deleted = true;
            self.dirty.set(true);
            return true;
        }
        false
    }

    /// Bring a soft-deleted book back into the normal views.
    pub fn restore(&mut self, id: &str) -> bool {
        let Some(book) = self.data.books.iter_mut().find(|b| b.id == id) else {
            return false;
        };
        if book.deleted {
            book.deleted = false;
            self.dirty.set(true);
            return true;
        }
        false
    }

    /// Forget a book permanently: removes its catalogue record and cached
    /// cover thumbnail. The user's book file is never deleted or modified.
    pub fn remove_permanently(&mut self, id: &str) -> bool {
        let Some(pos) = self.data.books.iter().position(|b| b.id == id) else {
            return false;
        };
        let book = self.data.books.remove(pos);
        let _ = std::fs::remove_file(cover_cache_path_in(&self.data_dir, &book.id));
        self.dirty.set(true);
        true
    }

    // ----- categories ------------------------------------------------------

    /// Create a category. Names are trimmed, internal whitespace collapsed,
    /// limited to 60 characters, and must be unique case-insensitively.
    /// Returns the stored name.
    pub fn add_category(&mut self, name: &str) -> Result<String, String> {
        let clean = normalize_category(name)?;
        let key = clean.to_lowercase();
        if let Some(existing) = self
            .data
            .categories
            .iter()
            .find(|c| c.to_lowercase() == key)
        {
            return Err(format!("Category “{existing}” already exists."));
        }
        self.data.categories.push(clean.clone());
        self.dirty.set(true);
        Ok(clean)
    }

    /// Delete a category and remove its membership from every book. Books are
    /// never deleted by this. Returns true when the category existed.
    pub fn delete_category(&mut self, name: &str) -> bool {
        let key = normalize_category(name)
            .unwrap_or_else(|_| name.trim().to_string())
            .to_lowercase();
        let Some(pos) = self
            .data
            .categories
            .iter()
            .position(|c| c.to_lowercase() == key)
        else {
            return false;
        };
        self.data.categories.remove(pos);
        for book in &mut self.data.books {
            book.categories.retain(|c| c.to_lowercase() != key);
        }
        self.dirty.set(true);
        true
    }

    /// Rename a category and all memberships. Returns the stored new name.
    pub fn rename_category(&mut self, old_name: &str, new_name: &str) -> Result<String, String> {
        let clean = normalize_category(new_name)?;
        let old_key = normalize_category(old_name)
            .unwrap_or_else(|_| old_name.trim().to_string())
            .to_lowercase();
        let Some(pos) = self
            .data
            .categories
            .iter()
            .position(|c| c.to_lowercase() == old_key)
        else {
            return Err(format!("Category “{}” no longer exists.", old_name.trim()));
        };
        let new_key = clean.to_lowercase();
        if let Some(other) = self
            .data
            .categories
            .iter()
            .enumerate()
            .find(|(i, c)| *i != pos && c.to_lowercase() == new_key)
            .map(|(_, c)| c)
        {
            return Err(format!("Category “{other}” already exists."));
        }
        self.data.categories[pos] = clean.clone();
        for book in &mut self.data.books {
            for c in &mut book.categories {
                if c.to_lowercase() == old_key {
                    *c = clean.clone();
                }
            }
        }
        self.dirty.set(true);
        Ok(clean)
    }

    /// Add or remove a category membership. Returns true when something
    /// changed. Unknown books/categories are ignored.
    pub fn set_book_category(&mut self, book_id: &str, category: &str, on: bool) -> bool {
        let lookup = category.trim().to_lowercase();
        let Some(canon) = self
            .data
            .categories
            .iter()
            .find(|c| c.to_lowercase() == lookup)
            .cloned()
        else {
            return false;
        };
        let Some(book) = self.data.books.iter_mut().find(|b| b.id == book_id) else {
            return false;
        };
        let canon_key = canon.to_lowercase();
        let present = book
            .categories
            .iter()
            .position(|c| c.to_lowercase() == canon_key);
        match (on, present) {
            (true, None) => {
                book.categories.push(canon);
                self.dirty.set(true);
                true
            }
            (false, Some(pos)) => {
                book.categories.remove(pos);
                self.dirty.set(true);
                true
            }
            _ => false,
        }
    }

    // ----- views -----------------------------------------------------------

    fn eligibility(
        &self,
        book: &LibraryBook,
        filter: &LibraryFilter,
        cat_key: Option<&str>,
    ) -> bool {
        match filter {
            LibraryFilter::Deleted => book.deleted,
            LibraryFilter::All => !book.deleted,
            LibraryFilter::RecentlyRead => !book.deleted && book.last_read_at.is_some(),
            LibraryFilter::Favorites => !book.deleted && book.favorite,
            LibraryFilter::Read => !book.deleted && book.read,
            LibraryFilter::Category(_) => {
                let key = cat_key.unwrap_or_default();
                !book.deleted && book.categories.iter().any(|c| c.to_lowercase() == key)
            }
        }
    }

    /// Indices into `self.data.books` visible for `filter` and `query`, in
    /// display order. Deleted books only appear in the `Deleted` view.
    /// Search: every whitespace-separated token must occur in title or author
    /// (case-insensitive). `All`/`Favorites`/`Read`/`Category` are sorted by
    /// natural case-insensitive title; `RecentlyRead` by most recent read
    /// first; `Deleted` by last-read (or added) time, newest first.
    pub fn visible_books(&self, filter: &LibraryFilter, query: &str) -> Vec<usize> {
        let tokens: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();
        let cat_key = match filter {
            LibraryFilter::Category(name) => Some(name.to_lowercase()),
            _ => None,
        };
        let books = &self.data.books;
        let mut out: Vec<usize> = Vec::new();
        for (i, book) in books.iter().enumerate() {
            if !self.eligibility(book, filter, cat_key.as_deref()) {
                continue;
            }
            if !book.matches_tokens(&tokens) {
                continue;
            }
            out.push(i);
        }
        match filter {
            LibraryFilter::RecentlyRead => out.sort_by(|&a, &b| {
                let (ba, bb) = (&books[a], &books[b]);
                bb.last_read_at
                    .cmp(&ba.last_read_at)
                    .then_with(|| compare_titles(ba, bb))
                    .then_with(|| ba.id.cmp(&bb.id))
            }),
            LibraryFilter::Deleted => out.sort_by(|&a, &b| {
                let (ba, bb) = (&books[a], &books[b]);
                let ka = ba.last_read_at.unwrap_or(ba.added_at);
                let kb = bb.last_read_at.unwrap_or(bb.added_at);
                kb.cmp(&ka)
                    .then_with(|| compare_titles(ba, bb))
                    .then_with(|| ba.id.cmp(&bb.id))
            }),
            _ => out.sort_by(|&a, &b| {
                compare_titles(&books[a], &books[b]).then_with(|| books[a].id.cmp(&books[b].id))
            }),
        }
        out
    }

    /// Number of books in a view, ignoring search.
    pub fn count_for(&self, filter: &LibraryFilter) -> usize {
        let cat_key = match filter {
            LibraryFilter::Category(name) => Some(name.to_lowercase()),
            _ => None,
        };
        self.data
            .books
            .iter()
            .filter(|b| self.eligibility(b, filter, cat_key.as_deref()))
            .count()
    }

    // ----- export / import -------------------------------------------------

    /// Write a self-contained, human-readable JSON export (metadata plus
    /// available cover PNGs as base64) atomically to any path. Parent folders
    /// are created. Existing books in this library are not modified.
    pub fn export_to(&self, path: &Path) -> Result<ExportReport, String> {
        let mut data = self.data.clone();
        data.sanitize();
        let mut covers: BTreeMap<String, String> = BTreeMap::new();
        for book in &data.books {
            if let Some(bytes) = self.cover_png_bytes(&book.id) {
                if bytes.len() <= MAX_COVER_BYTES {
                    covers.insert(book.id.clone(), base64_encode(&bytes));
                }
            }
        }
        let envelope = ExportEnvelope {
            format: EXPORT_FORMAT.to_string(),
            version: EXPORT_VERSION,
            exported_at: now_secs(),
            library: data,
            covers,
        };
        let mut bytes = serde_json::to_vec_pretty(&envelope)
            .map_err(|e| format!("cannot encode library export: {e}"))?;
        bytes.push(b'\n');
        let report = ExportReport {
            books: envelope.library.books.len(),
            covers: envelope.covers.len(),
            bytes: bytes.len(),
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create folder {}: {e}", parent.display()))?;
            }
        }
        settings::atomic_write(path, &bytes)?;
        Ok(report)
    }

    /// Merge a library export into this library.
    ///
    /// * Envelope `format` and `version` are validated; invalid JSON or a
    ///   foreign file is rejected with a clear error and changes nothing.
    /// * New books are added (with embedded covers written to the cache when
    ///   no local cover exists). Existing books matched by id or canonical
    ///   path are merged: categories are unioned, the explicit favorite/read
    ///   flags are OR-ed (never inferred from progress), progress/last-read
    ///   come from the more recent record, and the imported `deleted` flag is
    ///   applied as given.
    /// * Books not mentioned by the import are never removed or altered.
    /// * Invalid embedded covers are ignored (the cover is regenerated later).
    pub fn import_from(&mut self, path: &Path) -> Result<ImportReport, String> {
        let meta = std::fs::metadata(path)
            .map_err(|e| format!("Cannot open “{}”: {e}", display_path(path)))?;
        if !meta.is_file() {
            return Err(format!("“{}” is not a file.", display_path(path)));
        }
        if meta.len() > MAX_IMPORT_BYTES {
            return Err(format!(
                "This library file is too large to import ({:.1} MB; the limit is {} MB).",
                meta.len() as f64 / (1024.0 * 1024.0),
                MAX_IMPORT_BYTES / (1024 * 1024)
            ));
        }
        let bytes = std::fs::read(path)
            .map_err(|e| format!("Cannot read “{}”: {e}", display_path(path)))?;
        if bytes.len() as u64 > MAX_IMPORT_BYTES {
            return Err("This library file is too large to import.".into());
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
            "This file is not a Ketab library export (it is not valid JSON).".to_string()
        })?;
        let Some(object) = value.as_object() else {
            return Err("This file is not a Ketab library export.".into());
        };
        match object.get("format").and_then(|v| v.as_str()) {
            Some(f) if f == EXPORT_FORMAT => {}
            _ => {
                return Err(format!(
                    "This file is not a Ketab library export (expected format “{EXPORT_FORMAT}”)."
                ))
            }
        }
        let version = object
            .get("version")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "This library export has no version number.".to_string())?;
        if version != EXPORT_VERSION as u64 {
            return Err(format!("Unsupported library export version {version}. This version of Ketab can import version {EXPORT_VERSION}."));
        }
        let envelope: ExportEnvelope = serde_json::from_value(value)
            .map_err(|e| format!("This library export is damaged or incomplete: {e}"))?;
        let ExportEnvelope {
            exported_at: _,
            library: mut incoming,
            covers,
            ..
        } = envelope;
        incoming.sanitize();

        // Validate and decode embedded covers up-front; bad ones are skipped.
        let mut decoded_covers: HashMap<String, Vec<u8>> = HashMap::new();
        for (id, encoded) in &covers {
            // Reject absurd payloads before allocating the decoded buffer.
            if encoded.len() > MAX_COVER_BYTES * 2 {
                continue;
            }
            if let Ok(raw) = base64_decode(encoded) {
                if valid_cover_png(&raw) {
                    decoded_covers.insert(id.clone(), raw);
                }
            }
        }

        let mut report = ImportReport::default();

        // 1. Union top-level categories.
        let mut cat_keys: HashSet<String> = self
            .data
            .categories
            .iter()
            .map(|c| c.to_lowercase())
            .collect();
        for category in &incoming.categories {
            if cat_keys.insert(category.to_lowercase()) {
                self.data.categories.push(category.clone());
                report.categories_added += 1;
            }
        }
        let cat_canon: HashMap<String, String> = self
            .data
            .categories
            .iter()
            .map(|c| (c.to_lowercase(), c.clone()))
            .collect();

        // 2. Lookup maps over existing records.
        let mut by_path: HashMap<String, usize> = self
            .data
            .books
            .iter()
            .enumerate()
            .map(|(i, b)| (path_key(&b.path), i))
            .collect();
        let mut by_id: HashMap<String, usize> = self
            .data
            .books
            .iter()
            .enumerate()
            .map(|(i, b)| (b.id.clone(), i))
            .collect();

        // (final local id, id used in the export's cover map)
        let mut cover_jobs: Vec<(String, String)> = Vec::new();
        let mut changed = false;

        for mut inc in incoming.books {
            // Resolve the path on this machine when the file exists so a
            // moved/renamed library still dedupes against existing entries.
            if let Ok(canon) = std::fs::canonicalize(&inc.path) {
                inc.path = canon;
            }
            let pkey = path_key(&inc.path);
            let existing_idx = by_id
                .get(&inc.id)
                .copied()
                .or_else(|| by_path.get(&pkey).copied());
            let cats: Vec<String> = inc
                .categories
                .iter()
                .filter_map(|c| cat_canon.get(&c.to_lowercase()).cloned())
                .collect();

            if let Some(idx) = existing_idx {
                let cur = &mut self.data.books[idx];
                for c in cats {
                    if !cur
                        .categories
                        .iter()
                        .any(|x| x.to_lowercase() == c.to_lowercase())
                    {
                        cur.categories.push(c);
                    }
                }
                cur.favorite |= inc.favorite;
                cur.read |= inc.read;
                let incoming_newer = progress_cmp(
                    inc.last_read_at,
                    inc.progress_page,
                    inc.progress_total,
                    cur.last_read_at,
                    cur.progress_page,
                    cur.progress_total,
                );
                if incoming_newer == Ordering::Greater {
                    cur.progress_page = inc.progress_page;
                    cur.progress_total = inc.progress_total;
                }
                cur.last_read_at = match (cur.last_read_at, inc.last_read_at) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                cur.deleted = inc.deleted;
                if cur.title.trim().is_empty() && !inc.title.is_empty() {
                    cur.title = inc.title.clone();
                }
                if cur.author.trim().is_empty() && !inc.author.is_empty() {
                    cur.author = inc.author.clone();
                }
                if cur.kind.trim().is_empty() && !inc.kind.is_empty() {
                    cur.kind = inc.kind.clone();
                }
                if cur.added_at == 0 {
                    cur.added_at = inc.added_at;
                } else if inc.added_at > 0 && inc.added_at < cur.added_at {
                    cur.added_at = inc.added_at;
                }
                let final_id = cur.id.clone();
                if decoded_covers.contains_key(&inc.id) {
                    cover_jobs.push((final_id, inc.id.clone()));
                }
                report.merged += 1;
            } else {
                let mut new_book = inc.clone();
                new_book.categories = cats;
                let mut id = if valid_id(&inc.id) && !by_id.contains_key(&inc.id) {
                    inc.id.clone()
                } else {
                    id_for_key(&pkey)
                };
                if by_id.contains_key(&id) {
                    let base = id_for_key(&pkey);
                    let mut n = 2usize;
                    loop {
                        let candidate = format!("{base}-{n}");
                        if !by_id.contains_key(&candidate) {
                            id = candidate;
                            break;
                        }
                        n += 1;
                    }
                }
                new_book.id = id.clone();
                if new_book.title.trim().is_empty() {
                    new_book.title = fallback_title(&new_book.path);
                }
                if new_book.added_at == 0 {
                    new_book.added_at = now_secs();
                }
                let new_idx = self.data.books.len();
                by_id.insert(id.clone(), new_idx);
                by_path.entry(pkey).or_insert(new_idx);
                if decoded_covers.contains_key(&inc.id) {
                    cover_jobs.push((id.clone(), inc.id.clone()));
                }
                self.data.books.push(new_book);
                report.added += 1;
                changed = true;
            }
        }

        // 3. Write embedded covers only where no local cache file exists.
        for (final_id, incoming_id) in cover_jobs {
            let target = cover_cache_path_in(&self.data_dir, &final_id);
            if target.exists() {
                continue;
            }
            if let Some(raw) = decoded_covers.get(&incoming_id) {
                if write_cover_bytes(&self.data_dir, &final_id, raw).is_ok() {
                    report.covers_written += 1;
                }
            }
        }

        // 4. Sanitize merged state.
        let repaired = self.data.sanitize_inner();
        if changed
            || repaired
            || report.merged > 0
            || report.categories_added > 0
            || report.covers_written > 0
        {
            self.dirty.set(true);
        }
        Ok(report)
    }

    // ----- cover cache -----------------------------------------------------

    /// `data_dir/covers/<id>.png`.
    pub fn cover_cache_path(&self, id: &str) -> PathBuf {
        cover_cache_path_in(&self.data_dir, id)
    }

    /// Save a straight-alpha RGBA image as the cached PNG cover for `id`
    /// (typically 240x360). Writes atomically; bounded in size.
    pub fn save_cover_png(&self, id: &str, img: &image::RgbaImage) -> Result<(), String> {
        save_cover_png_to(&self.data_dir, id, img)
    }

    /// Load and decode the cached PNG cover for `id` as straight RGBA.
    pub fn load_cover_png(&self, id: &str) -> Result<image::RgbaImage, String> {
        load_cover_png_from(&self.data_dir, id)
    }

    /// Raw PNG bytes of the cached cover, if present and plausibly a PNG.
    pub fn cover_png_bytes(&self, id: &str) -> Option<Vec<u8>> {
        let path = cover_cache_path_in(&self.data_dir, id);
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() as usize > MAX_COVER_BYTES {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        if bytes.len() >= PNG_SIG.len()
            && bytes.len() <= MAX_COVER_BYTES
            && bytes.starts_with(&PNG_SIG)
        {
            Some(bytes)
        } else {
            None
        }
    }
}

enum AddOutcome {
    Added,
    Restored,
    Existing,
}

/// Serializable export envelope. `covers` maps book id -> base64 PNG.
#[derive(Serialize, Deserialize)]
struct ExportEnvelope {
    format: String,
    version: u32,
    #[serde(default)]
    exported_at: u64,
    library: LibraryData,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    covers: BTreeMap<String, String>,
}

// ---------------------------------------------------------------------------
// Cover cache helpers (free functions are used by the background cover worker)
// ---------------------------------------------------------------------------

/// Cache file name for an id. Ids are validated hex/alnum/-/_ strings; any
/// other character is replaced so an id can never escape the covers folder.
fn cover_file_name(id: &str) -> String {
    let safe: String = id
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{safe}.png")
}

/// `data_dir/covers/<id>.png` for an arbitrary data directory.
pub fn cover_cache_path_in(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join("covers").join(cover_file_name(id))
}

/// Write raw PNG bytes (already validated) atomically to the cover cache.
fn write_cover_bytes(data_dir: &Path, id: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_COVER_BYTES {
        return Err("cover image is too large to cache".into());
    }
    settings::atomic_write(&cover_cache_path_in(data_dir, id), bytes)
}

/// Encode a straight-alpha RGBA image as PNG and atomically store it in the
/// cover cache under `data_dir`.
pub fn save_cover_png_to(data_dir: &Path, id: &str, img: &image::RgbaImage) -> Result<(), String> {
    use image::ImageEncoder;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Err("cannot cache an empty cover image".into());
    }
    if w > MAX_COVER_EDGE || h > MAX_COVER_EDGE {
        return Err("cover image dimensions are too large to cache".into());
    }
    let mut out: Vec<u8> = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    encoder
        .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgba8)
        .map_err(|e| format!("cannot encode cover image: {e}"))?;
    if out.len() > MAX_COVER_BYTES {
        return Err("cover image is too large to cache".into());
    }
    settings::atomic_write(&cover_cache_path_in(data_dir, id), &out)
}

/// Read and decode a cached cover PNG as straight RGBA (bounded).
pub fn load_cover_png_from(data_dir: &Path, id: &str) -> Result<image::RgbaImage, String> {
    let path = cover_cache_path_in(data_dir, id);
    let meta = std::fs::metadata(&path).map_err(|_| "No cached cover".to_string())?;
    if !meta.is_file() {
        return Err("No cached cover".into());
    }
    if meta.len() as usize > MAX_COVER_BYTES {
        return Err("Cached cover is too large".into());
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("Cannot read cached cover: {e}"))?;
    if bytes.len() > MAX_COVER_BYTES {
        return Err("Cached cover is too large".into());
    }
    let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .map_err(|e| format!("Invalid cached cover: {e}"))?;
    let rgba = decoded.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 || w > MAX_COVER_EDGE || h > MAX_COVER_EDGE {
        return Err("Cached cover has an unsupported size".into());
    }
    Ok(rgba)
}

fn valid_cover_png(bytes: &[u8]) -> bool {
    if bytes.len() < PNG_SIG.len() || bytes.len() > MAX_COVER_BYTES || !bytes.starts_with(&PNG_SIG)
    {
        return false;
    }
    match image::load_from_memory_with_format(bytes, image::ImageFormat::Png) {
        Ok(img) => {
            let (w, h) = (img.width(), img.height());
            w > 0 && h > 0 && w <= MAX_COVER_EDGE && h <= MAX_COVER_EDGE
        }
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// Base64 (RFC 4648, standard alphabet, '=' padding) — small dependency-free
// ---------------------------------------------------------------------------

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding and no line breaks.
pub fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_ALPHABET[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_ALPHABET[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Decode standard base64. ASCII whitespace is ignored; any other invalid
/// character, bad padding or a length not divisible by four is an error.
pub fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    let mut values: Vec<u8> = Vec::with_capacity(text.len());
    let mut padding = 0usize;
    for &b in text.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            padding += 1;
            if padding > 2 {
                return Err("invalid base64 padding".into());
            }
            values.push(0);
            continue;
        }
        if padding > 0 {
            return Err("invalid base64: data after padding".into());
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("invalid base64 character".into()),
        };
        values.push(v);
    }
    if values.len() % 4 != 0 {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity(values.len() / 4 * 3);
    let chunks = values.len() / 4;
    for (i, chunk) in values.chunks_exact(4).enumerate() {
        // Padding is only legal in the final chunk: any non-'=' byte after a
        // '=' was already rejected above, so earlier chunks are always full.
        let take_padding = if i + 1 == chunks { padding } else { 0 };
        let n = ((chunk[0] as u32) << 18)
            | ((chunk[1] as u32) << 12)
            | ((chunk[2] as u32) << 6)
            | chunk[3] as u32;
        match take_padding {
            0 => {
                out.push(((n >> 16) & 0xFF) as u8);
                out.push(((n >> 8) & 0xFF) as u8);
                out.push((n & 0xFF) as u8);
            }
            1 => {
                out.push(((n >> 16) & 0xFF) as u8);
                out.push(((n >> 8) & 0xFF) as u8);
            }
            2 => {
                out.push(((n >> 16) & 0xFF) as u8);
            }
            _ => return Err("invalid base64 padding".into()),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Path / text helpers
// ---------------------------------------------------------------------------

/// 64-bit FNV-1a.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Lower-cased, prefix-free identity string for a path. On Windows this is
/// case-insensitive and strips the `\\?\` verbatim prefix so paths obtained
/// from different sources compare equal.
fn normalize_path_text(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        let trimmed = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            raw.into_owned()
        };
        trimmed.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

/// Identity key of a path: canonicalised when possible.
fn path_key(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    normalize_path_text(&resolved)
}

fn id_for_key(key: &str) -> String {
    format!("{:016x}", fnv1a64(key.as_bytes()))
}

/// Deterministic book id (16 hex chars) for a path, derived from its
/// canonical form via FNV-1a.
pub fn id_for_path(path: &Path) -> String {
    id_for_key(&path_key(path))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Path without the Windows `\\?\` / `\\?\UNC\` verbatim prefix, for display.
pub fn display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = raw.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
    }
    raw.into_owned()
}

fn collapse_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_category(name: &str) -> Result<String, String> {
    let clean = collapse_text(name);
    if clean.is_empty() {
        return Err("Category name cannot be empty.".into());
    }
    if clean.chars().any(|c| c.is_control()) {
        return Err("Category name contains invalid characters.".into());
    }
    if clean.chars().count() > MAX_CATEGORY_CHARS {
        return Err(format!(
            "Category name is too long (maximum {MAX_CATEGORY_CHARS} characters)."
        ));
    }
    Ok(clean)
}

fn fallback_title(path: &Path) -> String {
    let stem = crate::util::stem(path);
    let stem = stem.trim();
    if !stem.is_empty() {
        return stem.to_string();
    }
    let name = crate::util::file_name(path);
    let name = name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    "Untitled".to_string()
}

fn compare_titles(a: &LibraryBook, b: &LibraryBook) -> Ordering {
    natural_cmp(&a.title.to_lowercase(), &b.title.to_lowercase())
        .then_with(|| a.author.to_lowercase().cmp(&b.author.to_lowercase()))
}

/// Order two reading-progress records by recency: a later `last_read_at`
/// wins; ties (including both `None`) fall back to the further fraction.
fn progress_cmp(
    last_a: Option<u64>,
    page_a: usize,
    total_a: usize,
    last_b: Option<u64>,
    page_b: usize,
    total_b: usize,
) -> Ordering {
    let frac = |page: usize, total: usize| -> f32 {
        if total == 0 {
            0.0
        } else {
            (page.min(total.saturating_sub(1)) + 1) as f32 / total as f32
        }
    };
    let fa = frac(page_a, total_a);
    let fb = frac(page_b, total_b);
    let by_frac = || fa.partial_cmp(&fb).unwrap_or(Ordering::Equal);
    match (last_a, last_b) {
        (Some(a), Some(b)) => a.cmp(&b).then_with(by_frac),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => by_frac(),
    }
}

/// Keep a copy of a corrupt library file next to it so the user can recover
/// hand-edited data. Best effort; the original file is left in place.
fn backup_corrupt(path: &Path, data_dir: &Path) {
    let backup = data_dir.join("library.corrupt.json");
    if backup.exists() {
        return;
    }
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.is_file() && meta.len() <= MAX_LIBRARY_BYTES {
            let _ = std::fs::copy(path, &backup);
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Unique temp directory removed on drop.
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = TEMP_COUNTER.fetch_add(1, AtomicOrdering::SeqCst);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "ketab-library-test-{tag}-{}-{n}-{nanos}",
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

    fn manifest(rel: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
    }

    fn fixture(name: &str) -> PathBuf {
        manifest("tests/fixtures").join(name)
    }

    fn epub_path() -> PathBuf {
        fixture("sample.epub")
    }

    fn pdf_path() -> PathBuf {
        fixture("sample.pdf")
    }

    fn empty_library(dir: &TempDir) -> Library {
        Library {
            data: LibraryData::default(),
            data_dir: dir.path.clone(),
            dirty: Cell::new(false),
        }
    }

    fn synthetic_book(id: &str, title: &str, author: &str) -> LibraryBook {
        LibraryBook {
            id: id.into(),
            path: PathBuf::from(format!("C:/ketab-synthetic/{id}.epub")),
            title: title.into(),
            author: author.into(),
            kind: "EPUB".into(),
            added_at: 100,
            ..Default::default()
        }
    }

    fn synthetic_library(dir: &TempDir, books: Vec<LibraryBook>) -> Library {
        let mut lib = empty_library(dir);
        // Register categories mentioned by the fixture books first so sanitize
        // keeps their memberships.
        for book in &books {
            for category in &book.categories {
                if !lib
                    .data
                    .categories
                    .iter()
                    .any(|c| c.to_lowercase() == category.to_lowercase())
                {
                    lib.data.categories.push(category.clone());
                }
            }
        }
        lib.data.books = books;
        lib.data.sanitize();
        lib
    }

    #[test]
    fn base64_roundtrip_and_rejects_garbage() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        for original in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0u8, 255, 128, 10, 13, 200, 7],
        ] {
            let encoded = base64_encode(original);
            assert_eq!(
                base64_decode(&encoded).unwrap(),
                original,
                "roundtrip {encoded}"
            );
        }
        let junk: Vec<u8> = (0..1024u32)
            .map(|i| (i.wrapping_mul(73).wrapping_add(19) & 0xFF) as u8)
            .collect();
        assert_eq!(base64_decode(&base64_encode(&junk)).unwrap(), junk);
        assert!(base64_decode("!!!!").is_err());
        assert!(base64_decode("Zg=").is_err());
        assert!(base64_decode("Zg===").is_err());
        assert!(base64_decode("Zm9v!").is_err());
        assert!(base64_decode("Zg==Zg==").is_err());
        assert!(base64_decode("====").is_err());
        assert_eq!(base64_decode(" Zm9v\n").unwrap(), b"foo");
    }

    #[test]
    fn ids_are_deterministic_and_paths_compare_canonically() {
        let dir = TempDir::new("ids");
        let src = pdf_path();
        let canon = std::fs::canonicalize(&src).unwrap();
        let id1 = id_for_path(&src);
        let id2 = id_for_path(&canon);
        assert_eq!(id1, id2);
        assert_eq!(id1.len(), 16);
        assert!(id1.bytes().all(|b| b.is_ascii_hexdigit()));
        // A non-normalised spelling of the same existing file resolves to it.
        let detour = src
            .parent()
            .unwrap()
            .join(".")
            .join(src.file_name().unwrap());
        assert_eq!(id_for_path(&detour), id1);
        let lib = synthetic_library(&dir, vec![synthetic_book(&id1, "X", "")]);
        assert!(lib.find_by_path(&src).is_some());
        assert!(lib.find_by_path(&detour).is_some());
        assert!(lib.find_by_path(&dir.path.join("nope.pdf")).is_none());
        // Different files never share ids.
        assert_ne!(id_for_path(&epub_path()), id1);
    }

    #[test]
    fn save_load_roundtrip_persists_everything() {
        let dir = TempDir::new("roundtrip");
        let mut lib = empty_library(&dir);
        let id = lib.add_book(&epub_path()).unwrap();
        lib.add_category("Science Fiction").unwrap();
        lib.add_category("Favourites & picks").unwrap();
        assert!(lib.set_book_category(&id, "Science Fiction", true));
        assert_eq!(lib.toggle_favorite(&id), Some(true));
        assert!(lib.mark_opened(&id, 4, 20));
        assert!(
            !lib.find(&id).unwrap().read,
            "reading progress alone does not add a book to Read"
        );
        assert!(lib.set_read(&id, true));
        lib.save().unwrap();
        assert!(!lib.is_dirty());
        assert!(lib.library_file().is_file());
        let text = std::fs::read_to_string(lib.library_file()).unwrap();
        assert!(text.contains("\"version\": 1"));
        assert!(text.contains("Science Fiction"));
        assert!(text.trim_end().ends_with('}'));

        let back = Library::load_from(&dir.path);
        assert!(!back.is_dirty(), "clean file must load clean");
        assert_eq!(back.data, lib.data);
        let book = back.find(&id).unwrap();
        assert_eq!(book.title, "The Lantern Atlas");
        assert_eq!(book.favorite, true);
        assert_eq!(
            book.read, true,
            "the explicit Add to Read choice is persisted"
        );
        assert_eq!(book.categories, vec!["Science Fiction".to_string()]);
        assert_eq!(book.progress_page, 4);
        assert_eq!(book.progress_total, 20);
        assert!(book.last_read_at.is_some());
    }

    #[test]
    fn missing_partial_and_corrupt_files_recover() {
        let dir = TempDir::new("recover");
        // Missing -> empty, clean default.
        let missing = Library::load_from(&dir.path);
        assert!(missing.data.books.is_empty());
        assert!(missing.data.categories.is_empty());
        assert_eq!(missing.data.version, LIBRARY_VERSION);
        assert!(!missing.is_dirty());

        let path = dir.path.join("library.json");
        // Corrupt -> empty default, flagged dirty, backup kept.
        std::fs::write(&path, b"{ this is not json").unwrap();
        let corrupt = Library::load_from(&dir.path);
        assert!(corrupt.data.books.is_empty());
        assert!(corrupt.is_dirty());
        assert!(dir.path.join("library.corrupt.json").is_file());
        // Saving heals the file.
        corrupt.save().unwrap();
        let healed = Library::load_from(&dir.path);
        assert!(healed.data.books.is_empty());
        assert!(!healed.is_dirty());

        // Partial / hand-edited file: missing fields default, invariants fixed.
        let partial = r#"{
            "categories": ["  Sci-Fi ", "sci-fi", "", "Mystery", "mystery"],
            "books": [
                {"id": "abc", "path": "C:/books/one.epub", "title": "  One  ", "categories": ["SCI-FI", "Ghost", "sci-fi", "Mystery"], "future_field": 7},
                {"id": "abc", "path": "C:/books/two.epub", "title": "", "author": "  Ann  Author ", "progress_page": 99, "progress_total": 10},
                {"id": "abc", "path": "C:/books/one.epub", "title": "Duplicate path"},
                {"id": "", "path": "", "title": "No path"},
                {"id": "", "path": "C:/books/three.pdf"}
            ],
            "unknown_top_level": true
        }"#;
        std::fs::write(&path, partial).unwrap();
        let loaded = Library::load_from(&dir.path);
        assert_eq!(loaded.data.version, LIBRARY_VERSION);
        assert_eq!(
            loaded.data.categories,
            vec!["Sci-Fi".to_string(), "Mystery".to_string()]
        );
        assert_eq!(
            loaded.data.books.len(),
            3,
            "empty path dropped, duplicate path dropped"
        );
        let one = &loaded.data.books[0];
        assert_eq!(one.title, "One");
        assert_eq!(
            one.categories,
            vec!["Sci-Fi".to_string(), "Mystery".to_string()]
        );
        assert_eq!(one.kind, "");
        assert_eq!(one.favorite, false);
        let two = &loaded.data.books[1];
        assert_eq!(two.author, "Ann Author");
        assert_eq!(
            two.title, "two",
            "missing title falls back to the file stem"
        );
        assert_ne!(two.id, one.id, "duplicate ids are regenerated");
        assert_eq!(two.progress_page, 9);
        assert_eq!(two.progress_total, 10);
        let three = &loaded.data.books[2];
        assert_eq!(three.title, "three");
        assert_eq!(three.id, id_for_path(Path::new("C:/books/three.pdf")));
        assert!(loaded.is_dirty(), "repairs mark the library dirty");

        // Unknown top-level type is tolerated as corruption.
        std::fs::write(&path, b"[1, 2, 3]").unwrap();
        assert!(Library::load_from(&dir.path).data.books.is_empty());
    }

    #[test]
    fn add_epub_extracts_metadata_and_dedupes() {
        let dir = TempDir::new("add-epub");
        let mut lib = empty_library(&dir);
        let src = epub_path();
        assert!(lib.add_book(&src).is_ok(), "the fixture EPUB must open");
        let id = lib.add_book(&src).unwrap();
        let book = lib.find(&id).unwrap().clone();
        assert_eq!(book.title, "The Lantern Atlas");
        assert!(
            book.author.contains("SmileM8"),
            "author was {:?}",
            book.author
        );
        assert_eq!(book.kind, "EPUB");
        assert_eq!(book.path, std::fs::canonicalize(&src).unwrap());
        assert_eq!(book.id, id_for_path(&src));
        assert!(book.favorite == false && book.read == false && book.deleted == false);
        assert!(book.added_at > 0);
        assert!(book.categories.is_empty());
        assert_eq!(lib.data.books.len(), 1);

        // Same file via a non-normalised path is deduped (canonical comparison).
        let detour = src
            .parent()
            .unwrap()
            .join(".")
            .join(src.file_name().unwrap());
        assert_eq!(lib.add_book(&detour).unwrap(), id);
        assert_eq!(lib.data.books.len(), 1);

        // Errors for missing / unsupported / corrupt inputs never add records.
        let err = lib
            .add_book(&dir.path.join("does-not-exist.epub"))
            .unwrap_err();
        assert!(err.to_lowercase().contains("not found"), "{err}");
        let junk = dir.path.join("broken.epub");
        std::fs::write(&junk, b"definitely not an epub").unwrap();
        let err = lib.add_book(&junk).unwrap_err();
        assert!(err.contains("broken.epub"), "{err}");
        assert!(lib.add_book(&dir.path).is_err(), "folders are rejected");
        assert_eq!(lib.data.books.len(), 1);

        // add_books counts additions, ignores duplicates, collects errors.
        let (added, errors) =
            lib.add_books(&[src.clone(), pdf_path(), dir.path.join("missing.pdf")]);
        assert_eq!(added, 1);
        assert_eq!(errors.len(), 1);
        assert_eq!(lib.data.books.len(), 2);
        let pdf = lib.find_by_path(&pdf_path()).unwrap();
        assert_eq!(pdf.kind, "PDF");
        assert_eq!(pdf.id, id_for_path(&pdf_path()));
        assert!(!pdf.title.is_empty());
    }

    #[test]
    fn add_books_to_category_shelves_new_books_there_and_in_all() {
        let dir = TempDir::new("add-to-category");
        let mut lib = empty_library(&dir);
        assert_eq!(lib.add_category("My Shelf").unwrap(), "My Shelf");
        assert_eq!(lib.add_category("Second Shelf").unwrap(), "Second Shelf");

        let first = dir.path.join("first.epub");
        let second = dir.path.join("second.pdf");
        let third = dir.path.join("third.epub");
        std::fs::copy(epub_path(), &first).unwrap();
        std::fs::copy(pdf_path(), &second).unwrap();
        std::fs::copy(epub_path(), &third).unwrap();
        let missing = dir.path.join("missing.epub");

        // Multiple books plus one bad path: every valid book is added once and
        // filed under the active category; the bad path is only reported.
        let (added, errors) = lib.add_books_to_category(
            &[first.clone(), second.clone(), missing.clone()],
            "My Shelf",
        );
        assert_eq!(added, 2);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("missing.epub"), "{errors:?}");
        assert_eq!(lib.data.books.len(), 2);
        let first_id = lib.find_by_path(&first).unwrap().id.clone();
        let second_id = lib.find_by_path(&second).unwrap().id.clone();
        for id in [&first_id, &second_id] {
            assert_eq!(
                lib.find(id).unwrap().categories,
                vec!["My Shelf".to_string()]
            );
        }
        assert!(lib.is_dirty());

        // All is a virtual view of every non-deleted record, so the same books
        // are automatically there too, in natural title order, and in the shelf.
        let ids = |filter: &LibraryFilter| -> Vec<String> {
            lib.visible_books(filter, "")
                .into_iter()
                .map(|i| lib.data.books[i].id.clone())
                .collect()
        };
        let all_ids = ids(&LibraryFilter::All);
        let shelf_ids = ids(&LibraryFilter::Category("My Shelf".into()));
        assert_eq!(lib.count_for(&LibraryFilter::All), 2);
        assert_eq!(
            lib.count_for(&LibraryFilter::Category("My Shelf".into())),
            2
        );
        assert_eq!(shelf_ids, all_ids);
        assert!(all_ids.contains(&first_id) && all_ids.contains(&second_id));
        assert_eq!(
            lib.count_for(&LibraryFilter::Category("Second Shelf".into())),
            0
        );

        // Selecting the same files again from inside the shelf is idempotent:
        // no duplicate records, memberships, or changed order.
        let (added, errors) =
            lib.add_books_to_category(&[first.clone(), first.clone(), second.clone()], "My Shelf");
        assert_eq!(added, 0);
        assert!(errors.is_empty());
        assert_eq!(lib.data.books.len(), 2);
        assert_eq!(
            lib.find(&first_id).unwrap().categories,
            vec!["My Shelf".to_string()]
        );
        assert_eq!(
            lib.find(&second_id).unwrap().categories,
            vec!["My Shelf".to_string()]
        );
        assert_eq!(
            lib.data.categories,
            vec!["My Shelf".to_string(), "Second Shelf".to_string()]
        );

        // Looking up the active shelf case-insensitively stores the canonical
        // spelling and appends to existing memberships without reordering them.
        let (added, errors) = lib.add_books_to_category(&[first.clone()], "second shelf");
        assert_eq!(added, 0);
        assert!(errors.is_empty());
        assert_eq!(
            lib.find(&first_id).unwrap().categories,
            vec!["My Shelf".to_string(), "Second Shelf".to_string()]
        );
        assert_eq!(
            lib.count_for(&LibraryFilter::Category("My Shelf".into())),
            2
        );
        assert_eq!(
            lib.count_for(&LibraryFilter::Category("Second Shelf".into())),
            1
        );

        // A category that no longer exists when the picker returns is never
        // recreated or left dangling: the book still lands in All.
        let ghost = dir.path.join("ghost.epub");
        std::fs::copy(epub_path(), &ghost).unwrap();
        let (added, errors) = lib.add_books_to_category(&[ghost.clone()], "No Longer Exists");
        assert_eq!(added, 1);
        assert!(errors.is_empty());
        let ghost_id = lib.find_by_path(&ghost).unwrap().id.clone();
        assert!(lib.find(&ghost_id).unwrap().categories.is_empty());
        assert_eq!(lib.count_for(&LibraryFilter::All), 3);
        assert_eq!(
            lib.data.categories,
            vec!["My Shelf".to_string(), "Second Shelf".to_string()]
        );

        // Memberships are persisted with the catalogue and survive a reload.
        lib.save().unwrap();
        assert!(!lib.is_dirty());
        let reloaded = Library::load_from(&dir.path);
        assert_eq!(reloaded.data, lib.data);
        assert_eq!(
            reloaded.find(&first_id).unwrap().categories,
            vec!["My Shelf".to_string(), "Second Shelf".to_string()]
        );
        assert_eq!(
            reloaded.find(&second_id).unwrap().categories,
            vec!["My Shelf".to_string()]
        );
        assert_eq!(reloaded.count_for(&LibraryFilter::All), 3);
        assert_eq!(
            reloaded.count_for(&LibraryFilter::Category("My Shelf".into())),
            2
        );
        assert_eq!(
            reloaded.count_for(&LibraryFilter::Category("Second Shelf".into())),
            1
        );
    }

    #[test]
    fn add_books_to_category_restores_deleted_books_and_keeps_metadata() {
        let dir = TempDir::new("restore-to-category");
        let mut lib = empty_library(&dir);
        lib.add_category("Keep").unwrap();
        lib.add_category("Current").unwrap();
        let book_file = dir.path.join("returning.pdf");
        std::fs::copy(pdf_path(), &book_file).unwrap();
        let (added, errors) = lib.add_books(&[book_file.clone()]);
        assert_eq!((added, errors.len()), (1, 0));
        let id = lib.find_by_path(&book_file).unwrap().id.clone();
        assert_eq!(lib.toggle_favorite(&id), Some(true));
        assert!(lib.set_book_category(&id, "Keep", true));
        assert!(lib.soft_delete(&id));
        assert_eq!(lib.count_for(&LibraryFilter::Category("Current".into())), 0);
        assert_eq!(lib.count_for(&LibraryFilter::All), 0);

        // Re-adding the deleted book while viewing Current restores it and puts
        // it on that shelf as well as All, preserving its favorite flag and
        // earlier category order.
        let (added, errors) = lib.add_books_to_category(&[book_file.clone()], "Current");
        assert_eq!((added, errors.len()), (1, 0));
        let restored = lib.find(&id).unwrap();
        assert!(!restored.deleted);
        assert!(restored.favorite);
        assert_eq!(
            restored.categories,
            vec!["Keep".to_string(), "Current".to_string()]
        );
        assert_eq!(lib.count_for(&LibraryFilter::All), 1);
        assert_eq!(lib.count_for(&LibraryFilter::Category("Keep".into())), 1);
        assert_eq!(lib.count_for(&LibraryFilter::Category("Current".into())), 1);
        assert_eq!(
            lib.data.books.len(),
            1,
            "restoring reuses the existing record"
        );

        // Already present and already on Current: a no-op that does not dirty.
        lib.save().unwrap();
        let (added, errors) = lib.add_books_to_category(&[book_file.clone()], "Current");
        assert_eq!((added, errors.len()), (0, 0));
        assert!(!lib.is_dirty());
        assert_eq!(
            lib.find(&id).unwrap().categories,
            vec!["Keep".to_string(), "Current".to_string()]
        );
    }

    #[test]
    fn selecting_an_existing_book_from_a_category_adds_only_the_membership() {
        let dir = TempDir::new("existing-to-category");
        let mut lib = empty_library(&dir);
        lib.add_category("Current").unwrap();
        let book_file = dir.path.join("already.pdf");
        std::fs::copy(pdf_path(), &book_file).unwrap();
        let (added, errors) = lib.add_books(&[book_file.clone()]);
        assert_eq!((added, errors.len()), (1, 0));
        let id = lib.find_by_path(&book_file).unwrap().id.clone();
        assert!(lib.find(&id).unwrap().categories.is_empty());
        lib.save().unwrap();

        // The book is already in All. Picking it again from inside Current must
        // make it visible on that shelf too, without claiming a new addition.
        let (added, errors) = lib.add_books_to_category(&[book_file.clone()], "Current");
        assert_eq!((added, errors.len()), (0, 0));
        assert!(lib.is_dirty(), "adding the membership still needs saving");
        assert_eq!(lib.data.books.len(), 1);
        assert_eq!(
            lib.find(&id).unwrap().categories,
            vec!["Current".to_string()]
        );
        assert_eq!(lib.count_for(&LibraryFilter::All), 1);
        assert_eq!(lib.count_for(&LibraryFilter::Category("Current".into())), 1);
        let still = lib.find(&id).unwrap();
        assert!(
            !still.favorite && !still.read,
            "only the explicit favourite/read actions touch those flags"
        );
        lib.save().unwrap();
        assert_eq!(
            Library::load_from(&dir.path).find(&id).unwrap().categories,
            vec!["Current".to_string()]
        );

        // Plain add_books (used from All and other built-in views) still leaves
        // new books uncategorised.
        let plain = dir.path.join("plain.epub");
        std::fs::copy(epub_path(), &plain).unwrap();
        let (added, errors) = lib.add_books(&[plain.clone()]);
        assert_eq!((added, errors.len()), (1, 0));
        let plain_id = lib.find_by_path(&plain).unwrap().id.clone();
        assert!(lib.find(&plain_id).unwrap().categories.is_empty());
        assert_eq!(lib.count_for(&LibraryFilter::All), 2);
        assert_eq!(lib.count_for(&LibraryFilter::Category("Current".into())), 1);
    }

    #[test]
    fn filters_counts_search_and_sorting() {
        let dir = TempDir::new("filters");
        let mut a = synthetic_book("a", "dune messiah", "Frank Herbert");
        a.favorite = true;
        a.last_read_at = Some(300);
        a.progress_page = 4;
        a.progress_total = 10;
        a.categories = vec!["Sci-Fi".into()];

        let mut b = synthetic_book("b", "Book 10", "Frank Herbert");
        b.last_read_at = Some(500);
        b.read = true;

        let mut c = synthetic_book("c", "Book 2", "Ann Leckie");
        c.favorite = true;
        c.categories = vec!["Sci-Fi".into(), "Space Opera".into()];

        let mut d = synthetic_book("d", "Deleted Tale", "Ghost Writer");
        d.deleted = true;
        d.last_read_at = Some(900);

        let mut e = synthetic_book("e", "Another Gone", "Nobody");
        e.deleted = true;
        e.added_at = 1000;

        let mut f = synthetic_book("f", "Alpha", "");
        f.read = true;
        f.last_read_at = Some(400);
        f.categories = vec!["Space Opera".into()];

        let lib = synthetic_library(&dir, vec![a, b, c, d, e, f]);
        let ids = |filter: &LibraryFilter, q: &str| -> Vec<String> {
            lib.visible_books(filter, q)
                .into_iter()
                .map(|i| lib.data.books[i].id.clone())
                .collect()
        };
        let owned = |filter: &LibraryFilter| lib.count_for(filter);

        // All: non-deleted only, natural case-insensitive title order, numbers natural.
        assert_eq!(ids(&LibraryFilter::All, ""), vec!["f", "c", "b", "a"]);
        assert_eq!(owned(&LibraryFilter::All), 4);
        // Recently Read: non-deleted with last_read_at, most recent first.
        assert_eq!(ids(&LibraryFilter::RecentlyRead, ""), vec!["b", "f", "a"]);
        assert_eq!(owned(&LibraryFilter::RecentlyRead), 3);
        // Favorites: natural title order.
        assert_eq!(ids(&LibraryFilter::Favorites, ""), vec!["c", "a"]);
        assert_eq!(owned(&LibraryFilter::Favorites), 2);
        // Read: natural title order ("Alpha" before "Book 10").
        assert_eq!(ids(&LibraryFilter::Read, ""), vec!["f", "b"]);
        assert_eq!(owned(&LibraryFilter::Read), 2);
        // Category membership, case-insensitive lookup, natural title order.
        assert_eq!(
            ids(&LibraryFilter::Category("Sci-Fi".into()), ""),
            vec!["c", "a"]
        );
        assert_eq!(owned(&LibraryFilter::Category("sci-fi".into())), 2);
        assert_eq!(
            ids(&LibraryFilter::Category("Space Opera".into()), ""),
            vec!["f", "c"]
        );
        assert_eq!(owned(&LibraryFilter::Category("Missing".into())), 0);
        // Deleted: only deleted; newest last-read or added first; searchable.
        assert_eq!(ids(&LibraryFilter::Deleted, ""), vec!["e", "d"]);
        assert_eq!(owned(&LibraryFilter::Deleted), 2);
        assert_eq!(ids(&LibraryFilter::Deleted, "ghost"), vec!["d"]);

        // Search: title OR author, every token must match, case-insensitive.
        assert_eq!(ids(&LibraryFilter::All, "DUNE"), vec!["a"]);
        assert_eq!(ids(&LibraryFilter::All, "herbert"), vec!["b", "a"]);
        assert_eq!(ids(&LibraryFilter::All, "  herbert   book  "), vec!["b"]);
        assert_eq!(ids(&LibraryFilter::All, "frank dune"), vec!["a"]);
        assert_eq!(
            ids(&LibraryFilter::All, "dune leckie"),
            Vec::<String>::new()
        );
        assert_eq!(ids(&LibraryFilter::All, "   "), vec!["f", "c", "b", "a"]);
        assert_eq!(ids(&LibraryFilter::Favorites, "herbert"), vec!["a"]);
        assert_eq!(
            ids(&LibraryFilter::Category("sci-fi".into()), "leckie"),
            vec!["c"]
        );
        // Counts ignore search.
        assert_eq!(lib.count_for(&LibraryFilter::All), 4);
        // Natural case-insensitive ordering on a small mixed-case set.
        let lib2 = synthetic_library(
            &dir,
            vec![
                synthetic_book("1", "beta 10", ""),
                synthetic_book("2", "Beta 2", ""),
                synthetic_book("3", "alpha", ""),
                synthetic_book("4", "gamma", ""),
            ],
        );
        let order: Vec<String> = lib2
            .visible_books(&LibraryFilter::All, "")
            .into_iter()
            .map(|i| lib2.data.books[i].title.clone())
            .collect();
        assert_eq!(order, vec!["alpha", "Beta 2", "beta 10", "gamma"]);
    }

    #[test]
    fn category_lifecycle_and_validation() {
        let dir = TempDir::new("categories");
        let mut lib = synthetic_library(
            &dir,
            vec![synthetic_book("a", "A", ""), synthetic_book("b", "B", "")],
        );
        assert_eq!(lib.add_category("  Sci-Fi  ").unwrap(), "Sci-Fi");
        assert_eq!(lib.add_category("Space   Opera").unwrap(), "Space Opera");
        // Duplicate (case-insensitive) rejected with stored spelling in message.
        let dup = lib.add_category("sci-fi").unwrap_err();
        assert!(dup.contains("Sci-Fi"), "{dup}");
        assert!(lib.add_category("   ").unwrap_err().contains("empty"));
        let too_long = "x".repeat(MAX_CATEGORY_LEN_FOR_TESTS + 1);
        assert!(lib
            .add_category(&too_long)
            .unwrap_err()
            .contains("too long"));
        assert_eq!(
            lib.add_category(&"é".repeat(60)).unwrap().chars().count(),
            60
        );
        assert_eq!(lib.data.categories.len(), 3);

        // Membership toggles.
        assert!(lib.set_book_category("a", "Sci-Fi", true));
        assert!(
            !lib.set_book_category("a", "Sci-Fi", true),
            "already a member"
        );
        assert!(
            lib.set_book_category("b", "sci-fi", true),
            "lookup is case-insensitive"
        );
        assert!(lib.set_book_category("a", "Space Opera", true));
        assert!(!lib.set_book_category("a", "Nope", true));
        assert!(!lib.set_book_category("ghost", "Sci-Fi", true));
        assert_eq!(
            lib.find("a").unwrap().categories,
            vec!["Sci-Fi".to_string(), "Space Opera".to_string()]
        );
        assert!(lib.set_book_category("a", "sci-fi", false));
        assert!(!lib.set_book_category("a", "sci-fi", false));
        assert_eq!(
            lib.find("a").unwrap().categories,
            vec!["Space Opera".to_string()]
        );

        // Rename moves memberships and checks duplicates.
        assert_eq!(
            lib.rename_category("Space Opera", "New Space").unwrap(),
            "New Space"
        );
        assert_eq!(
            lib.find("a").unwrap().categories,
            vec!["New Space".to_string()]
        );
        assert!(lib
            .rename_category("New Space", "sci-fi")
            .unwrap_err()
            .contains("already exists"));
        assert!(lib.rename_category("No Such", "X").is_err());
        assert!(lib.rename_category("New Space", " ").is_err());
        assert_eq!(
            lib.data.categories,
            vec![
                "Sci-Fi".to_string(),
                "New Space".to_string(),
                "é".repeat(60)
            ]
        );

        // Deleting a category removes membership from every book, never books.
        assert!(lib.delete_category("sci-fi"));
        assert!(!lib.delete_category("sci-fi"));
        assert_eq!(
            lib.data.categories,
            vec!["New Space".to_string(), "é".repeat(60)]
        );
        assert_eq!(
            lib.find("a").unwrap().categories,
            vec!["New Space".to_string()]
        );
        assert!(lib.find("b").unwrap().categories.is_empty());
        assert!(lib.delete_category("New Space"));
        assert!(lib.find("a").unwrap().categories.is_empty());
        assert_eq!(lib.data.categories, vec!["é".repeat(60)]);
        assert_eq!(lib.data.books.len(), 2);
        assert_eq!(lib.find("a").unwrap().title, "A");

        // Unknown membership in hand-edited data is removed by sanitize.
        lib.data.categories.push("Temp".into());
        lib.data.books[0].categories.push("Temp".into());
        lib.data.books[0].categories.push("Dangling".into());
        lib.data.sanitize();
        assert_eq!(lib.data.books[0].categories, vec!["Temp".to_string()]);
        assert_eq!(lib.data.books.len(), 2);
    }

    const MAX_CATEGORY_LEN_FOR_TESTS: usize = 60;

    #[test]
    fn flags_soft_delete_restore_and_permanent_removal_keep_files() {
        let dir = TempDir::new("flags");
        // A real file that must survive permanent removal.
        let precious = dir.path.join("my precious book.epub");
        std::fs::write(&precious, b"pretend this is a book").unwrap();
        let id = id_for_path(&precious);
        let mut lib = synthetic_library(
            &dir,
            vec![LibraryBook {
                id: id.clone(),
                path: precious.clone(),
                title: "My Precious Book".into(),
                kind: "EPUB".into(),
                ..Default::default()
            }],
        );

        // Favorite toggles.
        assert_eq!(lib.toggle_favorite(&id), Some(true));
        assert!(lib.find(&id).unwrap().favorite);
        assert_eq!(lib.toggle_favorite(&id), Some(false));
        assert_eq!(lib.toggle_favorite("missing"), None);

        // Explicit read flag.
        assert!(lib.set_read(&id, true));
        assert!(!lib.set_read(&id, true));
        assert!(lib.find(&id).unwrap().read);
        assert!(lib.set_read(&id, false));
        assert!(!lib.find(&id).unwrap().read);

        // Soft delete hides from all views except Deleted; restore brings it back.
        assert!(lib.soft_delete(&id));
        assert!(!lib.soft_delete(&id));
        assert!(lib.find(&id).unwrap().deleted);
        assert!(lib.visible_books(&LibraryFilter::All, "").is_empty());
        assert!(lib.visible_books(&LibraryFilter::Favorites, "").is_empty());
        assert_eq!(lib.count_for(&LibraryFilter::Deleted), 1);
        assert_eq!(lib.count_for(&LibraryFilter::All), 0);
        assert!(precious.is_file());
        assert!(lib.restore(&id));
        assert!(!lib.restore(&id));
        assert_eq!(lib.visible_books(&LibraryFilter::All, ""), vec![0]);
        assert!(lib.find(&id).unwrap().favorite == false && !lib.find(&id).unwrap().read);

        // Re-adding a soft-deleted book restores the same record, keeping metadata.
        lib.add_category("Keep").unwrap();
        lib.set_book_category(&id, "Keep", true);
        lib.toggle_favorite(&id);
        lib.soft_delete(&id);
        // add_book validates the file by opening it, so use a real supported
        // file copy instead: a copy of the fixture PDF.
        let real = dir.path.join("copy.pdf");
        std::fs::copy(pdf_path(), &real).unwrap();
        let real_id = lib.add_book(&real).unwrap();
        lib.toggle_favorite(&real_id);
        assert!(lib.set_book_category(&real_id, "Keep", true));
        assert!(lib.soft_delete(&real_id));
        assert_eq!(lib.count_for(&LibraryFilter::Deleted), 2);
        let again = lib.add_book(&real).unwrap();
        assert_eq!(again, real_id);
        let restored = lib.find(&real_id).unwrap();
        assert!(
            !restored.deleted,
            "re-adding a soft-deleted book restores it"
        );
        assert!(
            restored.favorite,
            "existing metadata is preserved on restore"
        );
        assert_eq!(restored.categories, vec!["Keep".to_string()]);
        assert_eq!(
            lib.data
                .books
                .iter()
                .filter(|b| b.path == std::fs::canonicalize(&real).unwrap())
                .count(),
            1
        );

        // Permanent removal drops record + cached cover only, never the file.
        let cover = image::RgbaImage::from_pixel(COVER_W, COVER_H, image::Rgba([10, 20, 30, 255]));
        lib.save_cover_png(&real_id, &cover).unwrap();
        assert!(lib.cover_cache_path(&real_id).is_file());
        assert!(lib.remove_permanently(&real_id));
        assert!(!lib.remove_permanently(&real_id));
        assert!(lib.find(&real_id).is_none());
        assert!(
            !lib.cover_cache_path(&real_id).exists(),
            "cached cover is cleaned up"
        );
        assert!(
            real.is_file(),
            "remove_permanently must NEVER delete the user's book file"
        );
        assert_eq!(
            std::fs::read(&real).unwrap().len(),
            std::fs::metadata(pdf_path()).unwrap().len() as usize
        );
        // The synthetic record's file also survives.
        assert!(lib.remove_permanently(&id));
        assert!(precious.is_file());
        assert_eq!(std::fs::read(&precious).unwrap(), b"pretend this is a book");
        assert!(lib.data.books.is_empty());
    }

    #[test]
    fn mark_opened_tracks_progress_and_never_changes_read_flag() {
        let dir = TempDir::new("progress");
        let mut lib = synthetic_library(
            &dir,
            vec![synthetic_book("a", "A", ""), synthetic_book("b", "B", "")],
        );
        assert!(!lib.mark_opened("ghost", 0, 10));
        assert!(lib.mark_opened("a", 0, 10));
        assert!(
            lib.is_dirty(),
            "recording reading progress marks the library dirty"
        );
        let a = lib.find("a").unwrap();
        assert_eq!(a.progress_page, 0);
        assert_eq!(a.progress_total, 10);
        assert!(a.last_read_at.is_some());
        assert!(
            !a.read,
            "reading the first page of ten does not add the book to Read"
        );
        assert!(lib.mark_opened("a", 3, 10));
        assert_eq!(lib.find("a").unwrap().progress_page, 3);
        assert!(!lib.find("a").unwrap().read);
        assert!(lib.mark_opened("a", 8, 10));
        assert!(
            !lib.find("a").unwrap().read,
            "9 of 10 does not add the book to Read"
        );
        // A larger document replaces the total; still not in Read.
        assert!(lib.mark_opened("a", 8, 30));
        assert!(!lib.find("a").unwrap().read);
        assert_eq!(lib.find("a").unwrap().progress_total, 30);
        // The last page updates progress only. It must NEVER add the book to Read.
        assert!(lib.mark_opened("a", 29, 30));
        let a = lib.find("a").unwrap();
        assert!(
            !a.read,
            "reaching the very last page must not mark the book as read"
        );
        assert_eq!(a.progress_page, 29);
        assert_eq!(a.progress_total, 30);
        assert!(a.last_read_at.is_some());
        assert!((a.progress_fraction() - 1.0).abs() < 1e-6);
        assert_eq!(
            lib.count_for(&LibraryFilter::Read),
            0,
            "Read stays empty until the user adds a book"
        );
        assert_eq!(
            lib.count_for(&LibraryFilter::RecentlyRead),
            1,
            "reading still feeds Recently Read"
        );
        assert!(lib.mark_opened("a", 0, 30));
        assert!(
            !lib.find("a").unwrap().read,
            "re-reading from the start keeps read=false"
        );
        assert!(lib.mark_opened("a", 29, 30));
        assert!(!lib.find("a").unwrap().read);
        // Unknown total never adds a book to Read either.
        assert!(lib.mark_opened("b", 0, 0));
        assert!(!lib.find("b").unwrap().read);
        assert_eq!(lib.find("b").unwrap().progress_fraction(), 0.0);

        // "Add to Read" is an explicit choice and may happen before the end...
        assert!(lib.mark_opened("b", 1, 50));
        assert!(lib.set_read("b", true));
        assert!(lib.find("b").unwrap().read);
        assert!(
            !lib.set_read("b", true),
            "adding the same book again is a no-op"
        );
        // ...and reading afterwards, even to the end, leaves it in Read.
        assert!(lib.mark_opened("b", 49, 50));
        let b = lib.find("b").unwrap();
        assert!(b.read, "reading after Add to Read keeps the book in Read");
        assert_eq!(b.progress_page, 49);
        assert_eq!(b.progress_total, 50);
        assert!(lib.mark_opened("b", 0, 50));
        assert!(lib.find("b").unwrap().read);

        // "Remove from Read" is equally explicit and sticks across further
        // reading, including reaching the last page again.
        assert!(lib.set_read("b", false));
        assert!(!lib.find("b").unwrap().read);
        assert!(lib.mark_opened("b", 49, 50));
        let b = lib.find("b").unwrap();
        assert!(
            !b.read,
            "reading again after Remove from Read never re-adds the book"
        );
        assert_eq!(b.progress_page, 49);
        assert_eq!(b.progress_total, 50);
        assert_eq!(lib.count_for(&LibraryFilter::Read), 0);

        // Progress and the explicit flag both survive a save/reload cycle.
        assert!(lib.set_read("a", true));
        lib.save().unwrap();
        assert!(!lib.is_dirty());
        let back = Library::load_from(&dir.path);
        let a = back.find("a").unwrap();
        assert!(a.read, "the explicit Add to Read flag is persisted");
        assert_eq!(a.progress_page, 29);
        assert_eq!(a.progress_total, 30);
        assert!(a.last_read_at.is_some());
        assert!(
            !back.find("b").unwrap().read,
            "the explicit Remove from Read flag is persisted"
        );
        assert_eq!(back.find("b").unwrap().progress_page, 49);
        assert_eq!(back.count_for(&LibraryFilter::Read), 1);
    }

    #[test]
    fn set_read_marks_dirty_and_roundtrips_through_save() {
        let dir = TempDir::new("explicit-read");
        let mut lib = synthetic_library(&dir, vec![synthetic_book("a", "A", "")]);
        lib.save().unwrap();
        assert!(!lib.is_dirty());
        assert!(!lib.find("a").unwrap().read);
        // Unknown ids are ignored and do not dirty the library.
        assert!(!lib.set_read("ghost", true));
        assert!(!lib.is_dirty());
        // Adding to Read flags the library for saving.
        assert!(lib.set_read("a", true));
        assert!(lib.is_dirty(), "set_read(true) marks the library dirty");
        assert!(lib.find("a").unwrap().read);
        lib.save().unwrap();
        assert!(!lib.is_dirty());
        // Repeating the same state is a no-op.
        assert!(!lib.set_read("a", true));
        assert!(
            !lib.is_dirty(),
            "set_read to the current state leaves the library clean"
        );
        assert!(
            Library::load_from(&dir.path).find("a").unwrap().read,
            "Add to Read survives save"
        );
        // Removing from Read also marks dirty and is saved.
        assert!(lib.set_read("a", false));
        assert!(lib.is_dirty(), "set_read(false) marks the library dirty");
        assert!(!lib.find("a").unwrap().read);
        lib.save().unwrap();
        assert!(!lib.is_dirty());
        assert!(
            !Library::load_from(&dir.path).find("a").unwrap().read,
            "Remove from Read survives save"
        );
        assert!(!lib.set_read("a", false));
        assert!(!lib.is_dirty());
    }

    #[test]
    fn recently_read_orders_newest_first_after_mark_opened() {
        let dir = TempDir::new("recent");
        let mut lib = synthetic_library(
            &dir,
            vec![
                synthetic_book("a", "A", ""),
                synthetic_book("b", "B", ""),
                synthetic_book("c", "C", ""),
            ],
        );
        lib.mark_opened("a", 1, 10);
        // Ensure strictly increasing timestamps even on a coarse clock.
        lib.find_mut("a").unwrap().last_read_at = Some(1_000);
        lib.mark_opened("b", 1, 10);
        lib.find_mut("b").unwrap().last_read_at = Some(2_000);
        lib.mark_opened("c", 0, 5);
        lib.find_mut("c").unwrap().last_read_at = Some(3_000);
        let order: Vec<String> = lib
            .visible_books(&LibraryFilter::RecentlyRead, "")
            .into_iter()
            .map(|i| lib.data.books[i].id.clone())
            .collect();
        assert_eq!(order, vec!["c", "b", "a"]);
        // The timestamp written by mark_opened is current (not the forged one).
        lib.mark_opened("a", 2, 10);
        assert!(lib.find("a").unwrap().last_read_at.unwrap() >= 3_000);
        let first = lib.visible_books(&LibraryFilter::RecentlyRead, "")[0];
        assert_eq!(lib.data.books[first].id, "a");
    }

    #[test]
    fn cover_cache_roundtrip_and_safety() {
        let dir = TempDir::new("covers");
        let lib = empty_library(&dir);
        let mut img = image::RgbaImage::new(COVER_W, COVER_H);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgba([
                (x % 256) as u8,
                (y % 256) as u8,
                ((x + y) % 256) as u8,
                if x < 10 { 0 } else { 255 },
            ]);
        }
        lib.save_cover_png("abc123", &img).unwrap();
        assert_eq!(
            lib.cover_cache_path("abc123"),
            dir.path.join("covers").join("abc123.png")
        );
        assert!(lib.cover_cache_path("abc123").is_file());
        let back = lib.load_cover_png("abc123").unwrap();
        assert_eq!(back.dimensions(), (COVER_W, COVER_H));
        assert_eq!(
            back.as_raw(),
            img.as_raw(),
            "RGBA pixels survive PNG cache roundtrip"
        );
        let raw = lib.cover_png_bytes("abc123").unwrap();
        assert!(raw.starts_with(&PNG_SIG));
        assert_eq!(base64_decode(&base64_encode(&raw)).unwrap(), raw);
        // Missing cover.
        assert!(lib.load_cover_png("nope").is_err());
        assert!(lib.cover_png_bytes("nope").is_none());
        // Corrupt cached file is rejected.
        std::fs::write(lib.cover_cache_path("abc123"), b"not a png at all").unwrap();
        assert!(lib.load_cover_png("abc123").is_err());
        assert!(lib.cover_png_bytes("abc123").is_none());
        // Ids with path tricks stay inside covers/.
        let sneaky = lib.cover_cache_path("../../evil");
        assert_eq!(sneaky.parent().unwrap(), dir.path.join("covers"));
        assert!(!sneaky.to_string_lossy().contains(".."));
        assert!(lib
            .save_cover_png("../../evil", &image::RgbaImage::new(4, 4))
            .is_ok());
        assert!(dir.path.join("covers").join("______evil.png").is_file());
        // Empty images are rejected.
        assert!(lib
            .save_cover_png("empty", &image::RgbaImage::new(0, 0))
            .is_err());
    }

    #[test]
    fn export_import_roundtrip_into_fresh_library_preserves_flags_categories_and_covers() {
        let src_dir = TempDir::new("export-src");
        let dst_dir = TempDir::new("export-dst");
        let out_dir = TempDir::new("export-out");
        let mut src = synthetic_library(
            &src_dir,
            vec![
                synthetic_book("sci1", "Dune", "Frank Herbert"),
                synthetic_book("fan1", "Nightfall", "Isaac Asimov"),
                synthetic_book("gone1", "Old Book", "Someone"),
            ],
        );
        src.data.categories = vec!["Sci-Fi".into(), "Classics".into()];
        src.data.books[0].categories = vec!["Sci-Fi".into(), "Classics".into()];
        src.data.books[0].favorite = true;
        src.data.books[0].read = true;
        src.data.books[0].last_read_at = Some(1234);
        src.data.books[0].progress_page = 9;
        src.data.books[0].progress_total = 10;
        src.data.books[1].categories = vec!["Sci-Fi".into()];
        src.data.books[1].kind = "PDF".into();
        src.data.books[1].last_read_at = Some(555);
        src.data.books[1].progress_page = 2;
        src.data.books[1].progress_total = 40;
        src.data.books[2].deleted = true;
        src.data.books[2].added_at = 77;
        src.data.books[2].categories = vec!["Classics".into()];

        let mut cover0 = image::RgbaImage::new(COVER_W, COVER_H);
        for (x, y, px) in cover0.enumerate_pixels_mut() {
            *px = image::Rgba([
                (x * 3 % 256) as u8,
                (y * 5 % 256) as u8,
                ((x ^ y) % 256) as u8,
                if x + y < 40 { 128 } else { 255 },
            ]);
        }
        let mut cover1 = image::RgbaImage::new(COVER_W, COVER_H);
        for (x, y, px) in cover1.enumerate_pixels_mut() {
            *px = image::Rgba([250, (y % 256) as u8, (x % 256) as u8, 255]);
        }
        src.save_cover_png("sci1", &cover0).unwrap();
        src.save_cover_png("fan1", &cover1).unwrap();

        // Export into a nested folder that does not exist yet.
        let export_path = out_dir
            .path
            .join("nested")
            .join("deeper")
            .join("my library.json");
        let rep = src.export_to(&export_path).unwrap();
        assert_eq!(rep.books, 3);
        assert_eq!(rep.covers, 2);
        assert!(export_path.is_file());
        let text = std::fs::read_to_string(&export_path).unwrap();
        assert!(
            text.contains("\"format\": \"ketab-library\""),
            "human-readable envelope"
        );
        assert!(text.contains("\"version\": 1"));
        assert!(text.contains("\"exported_at\""));
        assert!(text.contains("\"covers\""));
        assert!(text.contains("\"progress_page\": 9"));
        assert!(
            !text.contains("cover_png"),
            "covers live in the dedicated map"
        );
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["format"], EXPORT_FORMAT);
        assert_eq!(parsed["version"], EXPORT_VERSION);
        assert!(parsed["exported_at"].as_u64().unwrap() > 0);
        assert!(parsed["library"]["books"].is_array());
        assert_eq!(parsed["covers"].as_object().unwrap().len(), 2);

        // Import into a fresh library.
        let mut dst = empty_library(&dst_dir);
        let irep = dst.import_from(&export_path).unwrap();
        assert_eq!(irep.added, 3);
        assert_eq!(irep.merged, 0);
        assert_eq!(irep.categories_added, 2);
        assert_eq!(irep.covers_written, 2);
        assert_eq!(dst.data.categories, src.data.categories);
        assert_eq!(
            dst.data.books, src.data.books,
            "metadata must roundtrip exactly"
        );
        assert!(dst.is_dirty());
        assert_eq!(
            dst.load_cover_png("sci1").unwrap().as_raw(),
            cover0.as_raw()
        );
        assert_eq!(
            dst.load_cover_png("fan1").unwrap().as_raw(),
            cover1.as_raw()
        );
        assert!(!dst.cover_cache_path("gone1").exists());
        dst.save().unwrap();
        let reloaded = Library::load_from(&dst_dir.path);
        assert_eq!(reloaded.data, src.data);

        // Re-importing into the same library writes no duplicate covers/books.
        let again = dst.import_from(&export_path).unwrap();
        assert_eq!(again.added, 0);
        assert_eq!(again.merged, 3);
        assert_eq!(again.covers_written, 0);
        assert_eq!(again.categories_added, 0);
        assert_eq!(dst.data.books.len(), 3);
        assert_eq!(dst.data.books, src.data.books);
    }

    #[test]
    fn export_without_covers_and_bad_embedded_cover_is_tolerated() {
        let dir = TempDir::new("export-nocover");
        let out_dir = TempDir::new("export-nocover-out");
        let lib = synthetic_library(&dir, vec![synthetic_book("a", "A", "Author")]);
        let path = out_dir.path.join("lib.json");
        let rep = lib.export_to(&path).unwrap();
        assert_eq!(rep.books, 1);
        assert_eq!(rep.covers, 0);
        // Inject garbage into the covers map: import still succeeds, cover skipped.
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["covers"] = serde_json::json!({"a": "bm90IGEgcG5n"});
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let fresh_dir = TempDir::new("export-nocover-dst");
        let mut fresh = empty_library(&fresh_dir);
        let rep = fresh.import_from(&path).unwrap();
        assert_eq!(rep.added, 1);
        assert_eq!(rep.covers_written, 0);
        assert!(fresh.load_cover_png("a").is_err());
        assert_eq!(fresh.find("a").unwrap().title, "A");
    }

    #[test]
    fn import_merge_semantics_union_flags_progress_and_never_drops_existing() {
        let src_dir = TempDir::new("merge-src");
        let dst_dir = TempDir::new("merge-dst");
        let out_dir = TempDir::new("merge-out");
        let mut src = synthetic_library(
            &src_dir,
            vec![
                synthetic_book("shared", "Shared New Title", "Imported Author"),
                synthetic_book("new", "Brand New", "New Author"),
            ],
        );
        src.data.categories = vec!["Sci-Fi".into(), "Imported Only".into()];
        src.data.books[0].categories = vec!["Sci-Fi".into(), "Imported Only".into()];
        src.data.books[0].favorite = false;
        src.data.books[0].read = false;
        src.data.books[0].last_read_at = Some(2_000);
        src.data.books[0].progress_page = 70;
        src.data.books[0].progress_total = 100;
        src.data.books[0].deleted = false;
        src.data.books[1].categories = vec!["Imported Only".into()];
        src.data.books[1].favorite = true;
        // Cover for the shared book; its id matches the existing record.
        let cover = image::RgbaImage::from_pixel(COVER_W, COVER_H, image::Rgba([1, 2, 3, 255]));
        src.save_cover_png("shared", &cover).unwrap();
        let export_path = out_dir.path.join("merge.json");
        src.export_to(&export_path).unwrap();

        // Existing library: same book id (progress older, favorite true, already
        // read, in a local category), another matched by canonical path only
        // (different id), a soft-deleted one the import restores, and an
        // unmentioned local book that must survive untouched.
        let mut local_shared = synthetic_book("shared", "Shared Old Title", "");
        local_shared.favorite = true;
        local_shared.read = true;
        local_shared.categories = vec!["Local Only".into()];
        local_shared.last_read_at = Some(1_000);
        local_shared.progress_page = 5;
        local_shared.progress_total = 100;
        local_shared.deleted = true; // imported says false -> restored

        let moved_file = src_dir.path.join("brand new.epub");
        std::fs::write(&moved_file, b"existing file").unwrap();
        let mut by_path_incoming =
            synthetic_book("imported-different-id", "Brand New", "New Author");
        by_path_incoming.path = moved_file.clone();
        by_path_incoming.read = true; // OR-ed into existing
        by_path_incoming.favorite = true; // OR-ed into existing
        by_path_incoming.categories = vec!["Imported Only".into()];

        let mut local_byname = synthetic_book("local-id-for-path", "Old Name", "");
        local_byname.path = moved_file.clone();
        local_byname.added_at = 50;

        let untouched = synthetic_book("untouched", "Untouched Local", "Local Author");

        let mut dst = synthetic_library(
            &dst_dir,
            vec![local_shared, local_byname, untouched.clone()],
        );
        dst.data.categories = vec!["Local Only".into()];

        // Export a custom variant where the second book is matched by path.
        let mut custom: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&export_path).unwrap()).unwrap();
        custom["library"]["books"][1] = serde_json::to_value(&by_path_incoming).unwrap();
        custom["library"]["books"][0]["deleted"] = serde_json::json!(false);
        std::fs::write(&export_path, serde_json::to_vec_pretty(&custom).unwrap()).unwrap();

        let rep = dst.import_from(&export_path).unwrap();
        assert_eq!(rep.added, 0, "both imported books match existing records");
        assert_eq!(rep.merged, 2);
        assert_eq!(
            rep.categories_added, 2,
            "Sci-Fi and Imported Only are new locally"
        );
        assert_eq!(
            rep.covers_written, 1,
            "embedded cover written for the shared id"
        );
        assert_eq!(dst.data.books.len(), 3, "no duplicates, nothing removed");

        let shared = dst.find("shared").unwrap();
        assert_eq!(shared.favorite, true, "favorite is OR-ed");
        assert_eq!(shared.read, true, "read is OR-ed");
        assert_eq!(
            shared.progress_page, 70,
            "more recent last_read_at wins progress"
        );
        assert_eq!(shared.progress_total, 100);
        assert_eq!(shared.last_read_at, Some(2_000));
        assert_eq!(
            shared.deleted, false,
            "imported deleted flag as given restores it"
        );
        assert_eq!(
            shared.title, "Shared Old Title",
            "existing non-empty metadata kept"
        );
        assert_eq!(
            shared.categories,
            vec![
                "Local Only".to_string(),
                "Sci-Fi".to_string(),
                "Imported Only".to_string()
            ]
        );
        assert_eq!(
            dst.load_cover_png("shared").unwrap().as_raw(),
            cover.as_raw()
        );

        let byname = dst.find("local-id-for-path").unwrap();
        assert_eq!(
            byname.favorite, true,
            "merged by canonical path, keeps local id"
        );
        assert_eq!(byname.read, true);
        assert_eq!(byname.title, "Old Name");
        assert_eq!(byname.added_at, 50, "earlier added_at kept");
        assert_eq!(byname.categories, vec!["Imported Only".to_string()]);
        assert!(
            dst.find("imported-different-id").is_none(),
            "no duplicate created for path match"
        );

        let untouched_after = dst.find("untouched").unwrap();
        assert_eq!(
            untouched_after, &untouched,
            "unmentioned local books are untouched"
        );
        assert_eq!(
            dst.data.categories,
            vec![
                "Local Only".to_string(),
                "Sci-Fi".to_string(),
                "Imported Only".to_string()
            ]
        );
        dst.save().unwrap();
        let reloaded = Library::load_from(&dst_dir.path);
        assert_eq!(reloaded.data, dst.data);
    }

    #[test]
    fn import_keeps_existing_when_it_has_newer_progress_and_applies_deleted_flag() {
        let src_dir = TempDir::new("merge-newest-src");
        let dst_dir = TempDir::new("merge-newest-dst");
        let out_dir = TempDir::new("merge-newest-out");
        let mut src = synthetic_library(&src_dir, vec![synthetic_book("a", "A", "")]);
        src.data.books[0].last_read_at = Some(1_000);
        src.data.books[0].progress_page = 1;
        src.data.books[0].progress_total = 10;
        src.data.books[0].deleted = true; // soft-deleted in the export
        let path = out_dir.path.join("older.json");
        src.export_to(&path).unwrap();

        let mut dst = synthetic_library(&dst_dir, vec![synthetic_book("a", "A", "")]);
        dst.data.books[0].last_read_at = Some(5_000);
        dst.data.books[0].progress_page = 8;
        dst.data.books[0].progress_total = 10;
        dst.data.books[0].read = true;
        dst.data.books[0].deleted = false;
        let rep = dst.import_from(&path).unwrap();
        assert_eq!(rep.merged, 1);
        let a = dst.find("a").unwrap();
        assert_eq!(a.progress_page, 8, "newer local progress kept");
        assert_eq!(a.progress_total, 10);
        assert_eq!(a.last_read_at, Some(5_000));
        assert_eq!(a.read, true);
        assert_eq!(a.deleted, true, "imported deleted flag is applied as given");
        assert_eq!(dst.count_for(&LibraryFilter::All), 0);
        assert_eq!(dst.count_for(&LibraryFilter::Deleted), 1);
    }

    #[test]
    fn import_preserves_explicit_read_flags_and_never_infers_read_from_progress() {
        let src_dir = TempDir::new("no-infer-src");
        let fresh_dir = TempDir::new("no-infer-fresh");
        let merge_dir = TempDir::new("no-infer-merge");
        let out_dir = TempDir::new("no-infer-out");
        let mut src = synthetic_library(
            &src_dir,
            vec![
                synthetic_book("finished", "Finished But Not Added", ""),
                synthetic_book("added", "Explicitly Added", ""),
            ],
        );
        // `finished` was read to the very last page but never explicitly added
        // to Read; `added` was explicitly added before being read.
        src.data.books[0].last_read_at = Some(2_000);
        src.data.books[0].progress_page = 9;
        src.data.books[0].progress_total = 10;
        assert!(!src.data.books[0].read);
        src.data.books[1].read = true;
        src.data.books[1].last_read_at = Some(1_500);
        src.data.books[1].progress_page = 2;
        src.data.books[1].progress_total = 10;
        let path = out_dir.path.join("read-flags.json");
        src.export_to(&path).unwrap();

        // Import into a fresh library: last-page progress is kept but read
        // stays false; only the explicit read=true flag comes back as true.
        let mut fresh = empty_library(&fresh_dir);
        fresh.import_from(&path).unwrap();
        let finished = fresh.find("finished").unwrap();
        assert_eq!(finished.progress_page, 9);
        assert_eq!(finished.progress_total, 10);
        assert!(
            !finished.read,
            "an export at the last page without an explicit flag must not enter Read"
        );
        assert!(
            fresh.find("added").unwrap().read,
            "explicit read=true flags survive import"
        );
        assert_eq!(fresh.count_for(&LibraryFilter::Read), 1);
        assert_eq!(fresh.count_for(&LibraryFilter::RecentlyRead), 2);

        // Merging into local records follows the same rule: progress comes
        // from the newer record, read is only the OR of explicit flags, and
        // reading to the end afterwards does not set it.
        let mut dst = synthetic_library(
            &merge_dir,
            vec![
                synthetic_book("finished", "Finished But Not Added", ""),
                synthetic_book("added", "Explicitly Added", ""),
            ],
        );
        dst.data.books[0].last_read_at = Some(1_000);
        dst.data.books[0].progress_page = 4;
        dst.data.books[0].progress_total = 10;
        dst.data.books[1].last_read_at = Some(3_000);
        dst.data.books[1].progress_page = 8;
        dst.data.books[1].progress_total = 10;
        assert!(!dst.data.books[1].read);
        let rep = dst.import_from(&path).unwrap();
        assert_eq!(rep.merged, 2);
        let finished = dst.find("finished").unwrap();
        assert_eq!(
            finished.progress_page, 9,
            "newer imported progress is merged"
        );
        assert!(
            !finished.read,
            "merging progress never turns the read flag on"
        );
        let added = dst.find("added").unwrap();
        assert_eq!(added.progress_page, 8, "newer local progress is kept");
        assert!(
            added.read,
            "the imported explicit read=true flag is OR-ed in"
        );
        assert!(dst.mark_opened("finished", 9, 10));
        assert!(
            !dst.find("finished").unwrap().read,
            "reading to the end after import still does not add the book to Read"
        );
    }

    #[test]
    fn import_rejects_invalid_files_without_changing_state() {
        let dir = TempDir::new("invalid-import");
        let files = TempDir::new("invalid-files");
        let mut lib = synthetic_library(&dir, vec![synthetic_book("keep", "Keep Me", "")]);
        lib.data.categories = vec!["Mine".into()];
        let before = lib.data.clone();

        let write = |name: &str, content: &str| -> PathBuf {
            let p = files.path.join(name);
            std::fs::write(&p, content).unwrap();
            p
        };
        // Missing file.
        let err = lib.import_from(&files.path.join("nope.json")).unwrap_err();
        assert!(err.to_lowercase().contains("cannot open"), "{err}");
        // Directory.
        assert!(lib.import_from(&files.path).is_err());
        // Not JSON.
        let err = lib
            .import_from(&write("garbage.json", "this is not json at all"))
            .unwrap_err();
        assert!(err.contains("not valid JSON"), "{err}");
        // Valid JSON, wrong shape.
        for (name, content) in [
            ("array.json", "[1, 2, 3]"),
            ("string.json", "\"hello\""),
            ("empty.json", "{}"),
            (
                "settings.json",
                r#"{"version": 1, "library_enabled": true, "theme": "night"}"#,
            ),
            (
                "other-format.json",
                r#"{"format": "some-other-app", "version": 1, "library": {"categories": [], "books": []}}"#,
            ),
            (
                "wrong-version.json",
                r#"{"format": "ketab-library", "version": 99, "library": {"categories": [], "books": []}}"#,
            ),
            (
                "zero-version.json",
                r#"{"format": "ketab-library", "version": 0, "library": {"categories": [], "books": []}}"#,
            ),
            (
                "missing-version.json",
                r#"{"format": "ketab-library", "library": {"categories": [], "books": []}}"#,
            ),
            (
                "missing-library.json",
                r#"{"format": "ketab-library", "version": 1, "exported_at": 5}"#,
            ),
            (
                "bad-library.json",
                r#"{"format": "ketab-library", "version": 1, "library": {"books": "not a list"}}"#,
            ),
        ] {
            let path = write(name, content);
            let err = lib.import_from(&path).unwrap_err();
            assert!(!err.is_empty(), "{name} should fail");
            if name == "wrong-version.json" {
                assert!(err.contains("version 99"), "{err}");
            }
            if name == "other-format.json" {
                assert!(err.contains("not a Ketab library export"), "{err}");
            }
            assert_eq!(lib.data, before, "{name} must not mutate the library");
            assert!(!lib.cover_cache_path("keep").exists());
        }
        // A valid envelope with zero books is a no-op, not an error.
        let empty_export = write(
            "empty-library.json",
            r#"{"format": "ketab-library", "version": 1, "exported_at": 1, "library": {"version": 1, "categories": [], "books": []}}"#,
        );
        let rep = lib.import_from(&empty_export).unwrap();
        assert_eq!(rep, ImportReport::default());
        assert_eq!(lib.data, before);
        assert!(!lib.is_dirty(), "no-op import leaves a clean library clean");
    }

    #[test]
    fn export_never_embeds_missing_cover_and_roundtrips_partial_png() {
        let dir = TempDir::new("partial-png");
        let out_dir = TempDir::new("partial-png-out");
        let lib = synthetic_library(&dir, vec![synthetic_book("a", "A", "")]);
        // RGBA with zero-alpha pixels must survive straight-alpha PNG conversion.
        let mut img = image::RgbaImage::new(COVER_W, COVER_H);
        for (x, _, px) in img.enumerate_pixels_mut() {
            let a = if x < 120 { 0u8 } else { 255 };
            *px = image::Rgba([200, 100, 50, a]);
        }
        lib.save_cover_png("a", &img).unwrap();
        let path = out_dir.path.join("partial.json");
        let rep = lib.export_to(&path).unwrap();
        assert_eq!(rep.covers, 1);
        let dst_dir = TempDir::new("partial-png-dst");
        let mut fresh = empty_library(&dst_dir);
        let rep = fresh.import_from(&path).unwrap();
        assert_eq!(rep.covers_written, 1);
        let loaded = fresh.load_cover_png("a").unwrap();
        assert_eq!(
            loaded.as_raw(),
            img.as_raw(),
            "alpha channel preserved through export/import"
        );
    }
}
