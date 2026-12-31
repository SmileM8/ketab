//! Remembered per-document view state: currently the single-page zoom of PDFs.
//!
//! The reader expects a PDF opened for the first time to start at actual 100%
//! instead of being shrunk to fit the window, and a PDF opened again to come
//! back at the percentage the reader last chose. That percentage is stored per
//! canonical document path ([`crate::annotations::doc_key`]) in a tiny,
//! human-readable JSON file under the per-user data folder, independently of
//! the optional library and of the global settings file:
//!
//! ```json
//! {
//!   "version": 1,
//!   "documents": {
//!     "c:/users/reader/books/report.pdf": {
//!       "zoom": 1.75
//!     }
//!   }
//! }
//! ```
//!
//! Scope and semantics:
//!
//! * Only PDFs (`Kind::Pdf`) are recorded here. EPUB, comics and images keep
//!   their existing initial fit behaviour and never write to this store.
//! * The zoom is a fixed magnification (1.0 == 100%), independent of the
//!   window size. It is only recorded from the normal single-page viewer:
//!   auto-fit on first layout, window resizing, continuous scroll, multi-page
//!   grids and Flow never write.
//! * Explicit zoom/fit actions in single-page PDF viewing (wheel, pinch,
//!   toolbar/keys, the editable percentage, 100%, Fit page/width, Reset and
//!   double-click) record the resulting effective percentage, including when
//!   such an action returns the live view to auto-fit. Later window resizes
//!   while auto-fit is active do not overwrite that stored value, so reopening
//!   restores the percentage produced by the reader's explicit action as a
//!   fixed zoom.
//! * Loading is forward tolerant: unknown fields are ignored, missing fields
//!   fall back to defaults, and a missing, corrupt or oversized file loads as
//!   an empty store (every PDF then opens at 100%). Entries whose zoom is not
//!   a finite positive number are dropped; other values are clamped to
//!   [`MIN_ZOOM`]`..=`[`MAX_ZOOM`].
//! * Writes are pretty-printed and go through [`crate::settings::atomic_write`]
//!   (temporary file + rename) so a crash cannot leave a half-written file.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// File name of the view-state store inside the per-user Ketab data folder.
pub const FILE_NAME: &str = "view_state.json";

/// On-disk format version.
const STORE_VERSION: u32 = 1;

/// Upper bound for a view-state file we are willing to read (4 MiB, enough for
/// tens of thousands of zoomed PDFs). The real file is a few hundred bytes;
/// anything larger is treated as corrupt so a replaced or runaway file cannot
/// stall or exhaust the reader at startup.
const MAX_STORE_BYTES: u64 = 4 * 1024 * 1024;

/// Hard zoom limits, identical to the viewer's own scale range (`MIN_ZOOM` /
/// `MAX_ZOOM` in `app.rs` are imported from here). Saved values are validated
/// and clamped against exactly what the viewer can display.
pub const MIN_ZOOM: f32 = 0.01;
pub const MAX_ZOOM: f32 = 512.0;

/// Remembered view values for one document.
///
/// Every field is optional and unknown fields are ignored, so a file written
/// by a newer version (for example one that also remembers a scroll offset)
/// still loads in this version with the values it understands.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DocView {
    /// Fixed single-page zoom factor (1.0 == 100%). `None` means no zoom was
    /// ever remembered for this document: a PDF then opens at 100%.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zoom: Option<f32>,
}

/// All remembered document view state, grouped by canonical document path.
///
/// `path` is the file this store reads from and saves to; it is never
/// serialized and is ignored by equality comparisons.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewState {
    pub version: u32,
    pub documents: BTreeMap<String, DocView>,
    #[serde(skip)]
    path: PathBuf,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            documents: BTreeMap::new(),
            path: view_state_path(),
        }
    }
}

impl PartialEq for ViewState {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version && self.documents == other.documents
    }
}

/// Default location of the view-state file: `<data dir>/view_state.json`.
fn view_state_path() -> PathBuf {
    crate::settings::data_dir().join(FILE_NAME)
}

/// Normalize one untrusted zoom value. Non-finite and non-positive values are
/// not zooms at all (`None`); positive values outside the viewer's range are
/// clamped to [`MIN_ZOOM`]`..=`[`MAX_ZOOM`].
fn clean_zoom(zoom: f32) -> Option<f32> {
    if zoom.is_finite() && zoom > 0.0 {
        Some(zoom.clamp(MIN_ZOOM, MAX_ZOOM))
    } else {
        None
    }
}

impl ViewState {
    /// Load view state stored as [`FILE_NAME`] inside `data_dir`.
    pub fn load_in(data_dir: &Path) -> Self {
        Self::load_from(&data_dir.join(FILE_NAME))
    }

    /// Load view state from `path`, tolerating missing, corrupt and oversized
    /// files. The returned store always points at `path`, so a later
    /// [`ViewState::save`] writes back there even if the file did not exist.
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
        let Ok(mut parsed) = serde_json::from_slice::<ViewState>(&bytes) else {
            return store;
        };
        // `path` is skipped by serde, so restore the caller's path explicitly.
        parsed.path = path.to_path_buf();
        parsed.sanitize();
        parsed
    }

    /// Save to the file this store was loaded from (or the default data-folder
    /// path for a default-constructed store).
    pub fn save(&self) -> Result<(), String> {
        if self.path.as_os_str().is_empty() {
            self.save_to(&view_state_path())
        } else {
            self.save_to(&self.path)
        }
    }

    /// Atomically write the store to `path`, creating parent folders as
    /// needed. Invalid entries are dropped and values clamped before writing;
    /// the in-memory store is not modified.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let mut clean = self.clone();
        clean.path = path.to_path_buf();
        clean.sanitize();
        let mut bytes = serde_json::to_vec_pretty(&clean)
            .map_err(|e| format!("cannot encode view state: {e}"))?;
        bytes.push(b'\n');
        crate::settings::atomic_write(path, &bytes)
    }

    /// Remembered fixed zoom for the document at `key`, if any. Values are
    /// validated and clamped again on the way out so a hand-edited or old
    /// in-memory store can never hand back an unusable scale.
    pub fn zoom(&self, key: &str) -> Option<f32> {
        self.documents
            .get(key)
            .and_then(|doc| doc.zoom)
            .and_then(clean_zoom)
    }

    /// Remember `zoom` for the document at `key`, clamped to the viewer's
    /// limits. Returns `true` only when the stored value actually changed;
    /// empty keys and non-finite or non-positive zooms are ignored and return
    /// `false`. This never touches the disk: callers batch changes and save
    /// through [`ViewState::save`] when their debounce expires or they leave.
    pub fn set_zoom(&mut self, key: &str, zoom: f32) -> bool {
        if key.trim().is_empty() {
            return false;
        }
        let Some(zoom) = clean_zoom(zoom) else {
            return false;
        };
        match self.documents.get(key).and_then(|doc| doc.zoom) {
            Some(old) if old == zoom => false,
            _ => {
                self.documents
                    .insert(key.to_string(), DocView { zoom: Some(zoom) });
                true
            }
        }
    }

    /// Repair loaded/untrusted data: give a zero/missing version its current
    /// value, drop empty keys, drop entries without a usable zoom and clamp
    /// the remaining zooms to the viewer's limits. Unknown fields were already
    /// ignored by serde, and the version of a newer file is preserved.
    fn sanitize(&mut self) {
        if self.version == 0 {
            self.version = STORE_VERSION;
        }
        self.documents.retain(|key, doc| {
            if key.trim().is_empty() {
                return false;
            }
            doc.zoom = doc.zoom.and_then(clean_zoom);
            doc.zoom.is_some()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_ID: AtomicU64 = AtomicU64::new(0);

    /// Unique temporary directory with automatic cleanup on drop.
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("ketab-viewstate-{tag}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn parse(text: &str) -> ViewState {
        // Mirrors `load_from` after serde: parsed data always goes through
        // sanitize before the viewer sees it.
        let mut state = serde_json::from_str::<ViewState>(text).unwrap();
        state.sanitize();
        state
    }

    #[test]
    fn set_zoom_tracks_only_real_changes_and_clamps_to_viewer_limits() {
        let mut state = ViewState::default();
        assert_eq!(state.zoom("c:/books/a.pdf"), None);
        assert!(!state.set_zoom("", 1.5), "empty keys are ignored");
        assert!(!state.set_zoom("  ", 1.5), "blank keys are ignored");
        assert!(!state.set_zoom("c:/books/a.pdf", 0.0), "zero is not a zoom");
        assert!(
            !state.set_zoom("c:/books/a.pdf", -2.0),
            "negative zoom is ignored"
        );
        assert!(
            !state.set_zoom("c:/books/a.pdf", f32::NAN),
            "NaN is ignored"
        );
        assert!(
            !state.set_zoom("c:/books/a.pdf", f32::INFINITY),
            "infinity is ignored"
        );
        assert!(state.documents.is_empty());
        assert_eq!(state.zoom("c:/books/a.pdf"), None);

        assert!(
            state.set_zoom("c:/books/a.pdf", 1.75),
            "first value is a change"
        );
        assert_eq!(state.zoom("c:/books/a.pdf"), Some(1.75));
        assert!(
            !state.set_zoom("c:/books/a.pdf", 1.75),
            "same value is not a change"
        );
        assert!(state.set_zoom("c:/books/a.pdf", 1.5));
        assert!(state.set_zoom("c:/books/b.pdf", 2.0));
        assert_eq!(
            state.zoom("c:/books/a.pdf"),
            Some(1.5),
            "documents are independent"
        );
        assert_eq!(state.zoom("c:/books/b.pdf"), Some(2.0));
        assert_eq!(state.zoom("c:/books/missing.pdf"), None);

        assert!(state.set_zoom("c:/books/tiny.pdf", 0.00001));
        assert_eq!(state.zoom("c:/books/tiny.pdf"), Some(MIN_ZOOM));
        assert!(state.set_zoom("c:/books/huge.pdf", 99999.0));
        assert_eq!(state.zoom("c:/books/huge.pdf"), Some(MAX_ZOOM));
        assert!(
            !state.set_zoom("c:/books/huge.pdf", 1e9),
            "already clamped to the same maximum"
        );
        assert!(
            state.set_zoom("c:/books/a.pdf", 1.0),
            "100% can be stored explicitly"
        );
        assert_eq!(state.zoom("c:/books/a.pdf"), Some(1.0));
    }

    #[test]
    fn save_and_reload_round_trips_a_small_human_readable_json_file() {
        let dir = TempDir::new("roundtrip");
        let path = dir.path.join(FILE_NAME);
        let mut state = ViewState::load_in(&dir.path);
        assert_eq!(state.version, STORE_VERSION);
        assert!(state.documents.is_empty());
        assert!(state.set_zoom("c:/books/a.pdf", 1.75));
        assert!(state.set_zoom("c:/books/b.pdf", 0.8));
        state.save().unwrap();
        assert!(
            path.is_file(),
            "save writes the file the store was loaded from"
        );
        let text = fs::read_to_string(&path).unwrap();
        // The file is pretty-printed, human-editable JSON with readable keys.
        assert!(text.contains("\"version\": 1"), "{text}");
        assert!(text.contains("\"documents\""), "{text}");
        assert!(text.contains("\"c:/books/a.pdf\""), "{text}");
        assert!(text.contains("\"zoom\": 1.75"), "{text}");
        assert!(text.ends_with('\n'));
        let raw: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(raw["documents"]["c:/books/a.pdf"]["zoom"], 1.75);
        assert_eq!(raw["documents"]["c:/books/b.pdf"]["zoom"], 0.8);
        // No staging files are left behind by the atomic write.
        let leftovers: Vec<_> = fs::read_dir(&dir.path)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "atomic write must clean up: {leftovers:?}"
        );

        let loaded = ViewState::load_in(&dir.path);
        assert_eq!(loaded.zoom("c:/books/a.pdf"), Some(1.75));
        assert_eq!(loaded.zoom("c:/books/b.pdf"), Some(0.8));
        assert_eq!(loaded.zoom("c:/books/c.pdf"), None);
        assert_eq!(loaded.version, STORE_VERSION);

        // A store loaded from a file writes back to that same file, and a
        // rewrite replaces the previous value cleanly.
        let mut again = ViewState::load_from(&path);
        assert!(again.set_zoom("c:/books/a.pdf", 1.25));
        again.save().unwrap();
        let reloaded = ViewState::load_in(&dir.path);
        assert_eq!(reloaded.zoom("c:/books/a.pdf"), Some(1.25));
        assert_eq!(
            reloaded.zoom("c:/books/b.pdf"),
            Some(0.8),
            "other documents survive a rewrite"
        );
        assert_eq!(reloaded.documents.len(), 2);
    }

    #[test]
    fn missing_corrupt_oversized_and_wrong_shaped_files_fallback_to_empty() {
        let dir = TempDir::new("fallback");
        let missing = ViewState::load_from(&dir.path.join("missing.json"));
        assert!(missing.documents.is_empty());

        let path = dir.path.join("corrupt.json");
        for (name, bytes) in [
            (
                "unterminated",
                &b"{\"version\":1,\"documents\":{\"a\":{\"zoom\":1.75"[..],
            ),
            ("wrong type", &b"{\"version\":\"one\",\"documents\":{}}"[..]),
            ("documents array", &b"{\"version\":1,\"documents\":[]}"[..]),
            ("not an object", &b"[1,2,3]"[..]),
            ("empty file", &b""[..]),
            (
                "bad zoom type",
                &b"{\"version\":1,\"documents\":{\"a\":{\"zoom\":\"big\"}}}"[..],
            ),
        ] {
            fs::write(&path, bytes).unwrap();
            let loaded = ViewState::load_from(&path);
            assert!(
                loaded.documents.is_empty(),
                "{name} must fall back to an empty store"
            );
            assert_eq!(loaded.zoom("a"), None, "{name} must not restore a zoom");
            assert_eq!(
                loaded.version, STORE_VERSION,
                "{name} still gets a usable version"
            );
        }

        // A directory in place of the file is ignored rather than read as data.
        let as_dir = dir.path.join("dir.json");
        fs::create_dir_all(&as_dir).unwrap();
        assert!(ViewState::load_from(&as_dir).documents.is_empty());

        // Oversized files are rejected before parsing.
        let huge = dir.path.join("huge.json");
        let mut bytes = Vec::with_capacity(MAX_STORE_BYTES as usize + 64);
        bytes.extend_from_slice(b"{\"version\":1,\"documents\":{\"a\":{\"zoom\":1.75}},\"pad\":\"");
        bytes.resize(MAX_STORE_BYTES as usize + 1, b'x');
        bytes.extend_from_slice(b"\"}");
        fs::write(&huge, &bytes).unwrap();
        assert!(
            ViewState::load_from(&huge).documents.is_empty(),
            "oversized file is ignored"
        );
    }

    #[test]
    fn invalid_entries_are_dropped_and_valid_values_clamped_while_neighbours_survive() {
        let dir = TempDir::new("sanitize");
        let path = dir.path.join(FILE_NAME);
        fs::write(
            &path,
            r#"{
                "version": 1,
                "documents": {
                    "zero": { "zoom": 0.0 },
                    "negative": { "zoom": -1.5 },
                    "blank": { "zoom": null },
                    "empty": { },
                    "tiny": { "zoom": 0.0001 },
                    "huge": { "zoom": 99999.0 },
                    "good": { "zoom": 1.75 },
                    "": { "zoom": 2.0 },
                    "   ": { "zoom": 2.0 }
                }
            }"#,
        )
        .unwrap();
        let loaded = ViewState::load_from(&path);
        assert_eq!(loaded.zoom("zero"), None, "zero is not a usable saved zoom");
        assert_eq!(
            loaded.zoom("negative"),
            None,
            "negative is not a usable saved zoom"
        );
        assert_eq!(loaded.zoom("blank"), None);
        assert_eq!(loaded.zoom("empty"), None);
        assert_eq!(loaded.zoom(""), None);
        assert_eq!(loaded.zoom("   "), None);
        assert_eq!(
            loaded.zoom("tiny"),
            Some(MIN_ZOOM),
            "tiny positive values clamp to the minimum"
        );
        assert_eq!(
            loaded.zoom("huge"),
            Some(MAX_ZOOM),
            "large values clamp to the maximum"
        );
        assert_eq!(
            loaded.zoom("good"),
            Some(1.75),
            "valid neighbours are unaffected"
        );

        // Saving the sanitized store writes only valid, clamped entries.
        let clean_path = dir.path.join("clean.json");
        loaded.save_to(&clean_path).unwrap();
        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&clean_path).unwrap()).unwrap();
        let docs = raw["documents"].as_object().unwrap();
        assert_eq!(docs.len(), 3, "only tiny, huge and good remain: {docs:?}");
        assert_eq!(docs["tiny"]["zoom"], MIN_ZOOM);
        assert_eq!(docs["huge"]["zoom"], MAX_ZOOM);
        assert_eq!(docs["good"]["zoom"], 1.75);
    }

    #[test]
    fn newer_and_partial_files_load_known_fields_and_ignore_the_rest() {
        // A newer writer may add fields at the top level and per document.
        let dir = TempDir::new("future");
        let path = dir.path.join(FILE_NAME);
        fs::write(
            &path,
            r#"{
                "version": 7,
                "future_flag": true,
                "documents": {
                    "c:/books/new.pdf": { "zoom": 1.25, "scroll": 420.0, "pins": [1, 2] }
                }
            }"#,
        )
        .unwrap();
        let loaded = ViewState::load_from(&path);
        assert_eq!(
            loaded.documents.len(),
            1,
            "the readable document survives unknown fields"
        );
        assert_eq!(loaded.zoom("c:/books/new.pdf"), Some(1.25));
        // The version of a newer file is kept as-is; its data is still usable.
        assert_eq!(loaded.version, 7);
        // Unknown fields are dropped on the next save, known ones preserved.
        let out = dir.path.join("out.json");
        loaded.save_to(&out).unwrap();
        let rewritten = ViewState::load_from(&out);
        assert_eq!(rewritten.zoom("c:/books/new.pdf"), Some(1.25));
        assert_eq!(rewritten.version, 7);

        // Missing fields fall back to defaults; unknown data is ignored.
        let partial = parse(r#"{ "mystery": { "x": 1 } }"#);
        assert_eq!(partial.version, STORE_VERSION);
        assert!(partial.documents.is_empty());
        let zero = parse(r#"{ "version": 0, "documents": { "a": { "zoom": 2.0 } } }"#);
        assert_eq!(zero.zoom("a"), Some(2.0));
        assert_eq!(zero.version, STORE_VERSION, "zero version is repaired");
    }

    #[test]
    fn save_creates_missing_parent_folders_atomically() {
        let dir = TempDir::new("parents");
        let nested = dir.path.join("a").join("b").join(FILE_NAME);
        let mut state = ViewState::default();
        assert!(state.set_zoom("c:/books/a.pdf", 1.5));
        state.save_to(&nested).unwrap();
        assert_eq!(
            ViewState::load_from(&nested).zoom("c:/books/a.pdf"),
            Some(1.5)
        );
        // Saving twice replaces the file cleanly.
        assert!(state.set_zoom("c:/books/a.pdf", 2.25));
        state.save_to(&nested).unwrap();
        let loaded = ViewState::load_from(&nested);
        assert_eq!(loaded.zoom("c:/books/a.pdf"), Some(2.25));
        assert_eq!(loaded.documents.len(), 1);
    }
}
