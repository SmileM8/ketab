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

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Current on-disk format version.
const STORE_VERSION: u32 = 1;

/// Upper bound for an annotations file we are willing to read. Anything
/// larger is treated as corrupt: the reader must stay responsive even if the
/// file was replaced by something unexpected.
const MAX_STORE_BYTES: u64 = 16 * 1024 * 1024;

/// Notes and bookmarks belonging to one document.
///
/// Pages are zero-based indices into the document's page list. Notes are kept
/// sorted by page through the `BTreeMap`; bookmarks are unique and sorted
/// through the `BTreeSet`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DocAnnotations {
    pub notes: BTreeMap<usize, String>,
    pub bookmarks: BTreeSet<usize>,
}

impl DocAnnotations {
    fn is_empty(&self) -> bool {
        self.notes.is_empty() && self.bookmarks.is_empty()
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
        Self { version: STORE_VERSION, documents: BTreeMap::new(), path: annotations_path() }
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
        let store = Self { path: path.to_path_buf(), ..Self::default() };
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
        let mut bytes = serde_json::to_vec_pretty(&clean).map_err(|e| format!("cannot encode annotations: {e}"))?;
        bytes.push(b'\n');
        crate::settings::atomic_write(path, &bytes)
    }

    /// Annotations for `key`, if the document has any.
    pub fn doc(&self, key: &str) -> Option<&DocAnnotations> {
        self.documents.get(key)
    }

    /// Note stored for `page`, or an empty string if the page has no note.
    pub fn note(&self, key: &str, page: usize) -> String {
        self.documents.get(key).and_then(|doc| doc.notes.get(&page)).cloned().unwrap_or_default()
    }

    /// Store `text` as the note for `page`.
    ///
    /// Whitespace-only text removes the note. Any other text is stored
    /// verbatim (leading/trailing whitespace and line breaks are the user's).
    /// Returns `true` only when the stored value actually changed.
    pub fn set_note(&mut self, key: &str, page: usize, text: &str) -> bool {
        let existing = self.documents.get(key).and_then(|doc| doc.notes.get(&page)).map(String::as_str);
        if text.trim().is_empty() {
            if existing.is_none() {
                return false;
            }
            if let Some(doc) = self.documents.get_mut(key) {
                doc.notes.remove(&page);
                if doc.is_empty() {
                    self.documents.remove(key);
                }
            }
            true
        } else {
            if existing == Some(text) {
                return false;
            }
            self.documents.entry(key.to_owned()).or_default().notes.insert(page, text.to_owned());
            true
        }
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
            .map(|doc| doc.notes.values().filter(|text| !text.trim().is_empty()).count())
            .unwrap_or(0)
    }

    pub fn is_bookmarked(&self, key: &str, page: usize) -> bool {
        self.documents.get(key).is_some_and(|doc| doc.bookmarks.contains(&page))
    }

    /// Toggle the bookmark on `page` and return its new state (`true` =
    /// bookmarked).
    pub fn toggle_bookmark(&mut self, key: &str, page: usize) -> bool {
        if self.is_bookmarked(key, page) {
            self.set_bookmark(key, page, false);
            false
        } else {
            self.set_bookmark(key, page, true);
            true
        }
    }

    /// Explicitly add or remove the bookmark on `page`.
    pub fn set_bookmark(&mut self, key: &str, page: usize, on: bool) {
        if on {
            self.documents.entry(key.to_owned()).or_default().bookmarks.insert(page);
        } else if let Some(doc) = self.documents.get_mut(key) {
            doc.bookmarks.remove(&page);
            if doc.is_empty() {
                self.documents.remove(key);
            }
        }
    }

    /// All bookmarked pages for `key`, sorted ascending.
    pub fn bookmarks(&self, key: &str) -> Vec<usize> {
        self.documents.get(key).map(|doc| doc.bookmarks.iter().copied().collect()).unwrap_or_default()
    }

    /// Repair loaded data: drop whitespace-only notes and documents that have
    /// neither notes nor bookmarks, and give a zero/missing version its
    /// current value. Non-empty note text is preserved exactly.
    fn sanitize(&mut self) {
        if self.version == 0 {
            self.version = STORE_VERSION;
        }
        for doc in self.documents.values_mut() {
            doc.notes.retain(|_, text| !text.trim().is_empty());
        }
        self.documents.retain(|_, doc| !doc.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let path = std::env::temp_dir().join(format!("ketab-annotations-{tag}-{}-{unique}-{nanos}", std::process::id()));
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
        assert_eq!(store, AnnotationStore::load_from(&std::env::temp_dir().join("ketab-annotations-definitely-missing.json")));
    }

    #[test]
    fn set_note_trims_only_whitespace_and_reports_changes() {
        let mut store = AnnotationStore::default();
        assert_eq!(store.note("book", 0), "");
        assert_eq!(store.note_count("book"), 0);

        assert!(store.set_note("book", 0, "Hello"));
        assert!(!store.set_note("book", 0, "Hello"), "same text is not a change");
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
        assert!(!store.set_note("book", 0, "   "), "removing a missing note is not a change");
        assert!(!store.set_note("book", 7, "   "), "never stored, so nothing changed");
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
        store.documents.get_mut("sorted").unwrap().notes.insert(3, "   \n".into());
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
        assert!(store.toggle_bookmark("book", 4), "toggle on an unbookmarked page adds it and returns the new state");
        assert!(store.is_bookmarked("book", 4));
        assert!(store.toggle_bookmark("book", 1));
        assert!(store.toggle_bookmark("book", 9));
        assert_eq!(store.bookmarks("book"), vec![1, 4, 9]);

        assert!(!store.toggle_bookmark("book", 4), "toggling an existing bookmark removes it");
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

        store.save().expect("save() writes the path supplied to load_from");
        assert!(path_a.is_file(), "load_from must set the path save() writes to");
        assert!(!path_b.exists());

        let loaded = AnnotationStore::load_from(&path_a);
        assert_eq!(loaded, store);
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.note("doc/a", 12), exact);
        assert_eq!(loaded.notes("doc/a"), vec![(3, "Early page".to_string()), (12, exact.to_string())]);
        assert_eq!(loaded.bookmarks("doc/a"), vec![1, 8]);
        assert_eq!(loaded.note("doc/b", 0), "Other document");

        // save_to writes the requested path; loading from there retargets save().
        store.save_to(&path_b).expect("save_to creates missing parent folders");
        assert!(path_b.is_file());
        let mut retargeted = AnnotationStore::load_from(&path_b);
        assert_eq!(retargeted, store);
        assert!(retargeted.set_note("doc/a", 3, "Edited on the second path"));
        retargeted.save().expect("save() follows the second path");
        let reread_b = AnnotationStore::load_from(&path_b);
        assert_eq!(reread_b.note("doc/a", 3), "Edited on the second path");
        assert_eq!(AnnotationStore::load_from(&path_a).note("doc/a", 3), "Early page");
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
            assert_eq!(store, AnnotationStore::default(), "corrupt input must load empty: {:?}", String::from_utf8_lossy(junk));
            assert_eq!(store.version, 1);
            // Even after corruption, the path is remembered for the next save.
            fs::remove_file(&path).unwrap();
            let mut recovered = AnnotationStore::load_from(&path);
            assert!(recovered.set_note("k", 0, "fresh"));
            recovered.save().expect("save() after loading a missing file writes there");
            assert_eq!(AnnotationStore::load_from(&path).note("k", 0), "fresh");
        }

        // Oversized files are rejected without parsing.
        let oversized = vec![b' '; MAX_STORE_BYTES as usize + 1];
        fs::write(&path, &oversized).unwrap();
        assert_eq!(AnnotationStore::load_from(&path), AnnotationStore::default());
        fs::remove_file(&path).unwrap();

        // A directory at the target path is not a readable file.
        let directory = dir.file("a-directory");
        fs::create_dir_all(&directory).unwrap();
        assert_eq!(AnnotationStore::load_from(&directory), AnnotationStore::default());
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
        assert_eq!(store.version, 1, "zero version is repaired to the current version");
        assert_eq!(store.documents.len(), 2);
        assert!(store.doc("only-blank-notes").is_none());
        let keep = store.doc("keep").expect("document with content survives");
        assert_eq!(keep.notes.len(), 2);
        assert_eq!(keep.notes.get(&2).map(String::as_str), Some("  padded text  "));
        assert_eq!(keep.notes.get(&6).map(String::as_str), Some("line\nbreak"));
        assert_eq!(keep.bookmarks.iter().copied().collect::<Vec<_>>(), vec![1, 9]);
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
            DocAnnotations { notes: BTreeMap::from([(0, "   ".into()), (1, " real ".into())]), bookmarks: BTreeSet::new() },
        );
        dirty.documents.insert("blank".into(), DocAnnotations::default());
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
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir_name = format!("ketab-doc-key-test-{}-{unique}-{nanos}", std::process::id());
        let rel_dir = PathBuf::from("target").join("annotation-test-tmp").join(&dir_name);
        let abs_dir = cwd.join(&rel_dir);
        fs::create_dir_all(&abs_dir).expect("create key test dir");

        let rel_file = rel_dir.join("Book One.pdf");
        let abs_file = abs_dir.join("Book One.pdf");
        let other_file = abs_dir.join("Book Two.pdf");
        fs::write(&abs_file, b"one").unwrap();
        fs::write(&other_file, b"two").unwrap();

        let rel_key = doc_key(&rel_file);
        let abs_key = doc_key(&abs_file);
        assert_eq!(rel_key, abs_key, "relative and absolute paths to the same file share one key");
        assert_ne!(abs_key, doc_key(&other_file), "different files get different keys");
        assert!(!abs_key.is_empty());
        assert!(!abs_key.contains('\\'), "keys prefer forward slashes: {abs_key}");
        #[cfg(windows)]
        assert_eq!(abs_key, abs_key.to_lowercase(), "Windows keys are lowercase");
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
        let _ = fs::remove_dir(abs_dir.parent().map(|p| p.to_path_buf()).unwrap_or_default());
        let _ = fs::remove_dir(cwd.join("target").join("annotation-test-tmp"));
    }
}
