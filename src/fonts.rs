//! Font catalogue and resolution for reflowable (EPUB) books.
//!
//! Built-in families reuse the PDF engine's cached system-font lookup. User
//! fonts are validated once at import time, copied into `<data dir>/fonts/` and
//! resolved for all four typographic roles (regular, bold, italic, bold italic).
//! There is no global mutable state here: the caller owns the settings, persists
//! them after a successful import/removal and reflows when the selection changes.

use ab_glyph::FontArc;
use crate::pdf::font::{fallback, Family};
use crate::settings::{atomic_write, CustomFont, FontSettings};
use std::path::{Component, Path};

/// Built-in family keys and the labels shown to the user.
pub const BUILTIN_FONTS: [(&str, &str); 3] = [("serif", "Serif"), ("sans", "Sans Serif"), ("mono", "Monospace")];

/// Largest single font file accepted by [`import_font`].
const MAX_FONT_BYTES: u64 = 48 * 1024 * 1024;
const UNAVAILABLE_LABEL: &str = "Serif (custom font unavailable)";
const DEFAULT_CUSTOM_NAME: &str = "Custom font";

/// The faces needed to lay out one book, plus a label for the UI/status line.
#[derive(Clone)]
pub struct ResolvedFonts {
    pub body: FontArc,
    pub bold: FontArc,
    pub italic: FontArc,
    pub bold_italic: FontArc,
    /// "Serif", "Sans Serif", "Monospace", the custom font's friendly name, or
    /// a serif fallback label when a custom font cannot be loaded.
    pub family_label: String,
}

fn builtin_label(key: &str) -> Option<&'static str> {
    BUILTIN_FONTS.iter().find(|(k, _)| *k == key).map(|(_, label)| *label)
}

fn builtin_key(family: &str) -> Option<&'static str> {
    match family {
        "serif" => Some("serif"),
        "sans" => Some("sans"),
        "mono" => Some("mono"),
        _ => None,
    }
}

/// Resolve one of the built-in families through the PDF engine's cache.
fn builtin(key: &str) -> ResolvedFonts {
    let (key, family) = match key {
        "sans" => ("sans", Family::Sans),
        "mono" => ("mono", Family::Mono),
        _ => ("serif", Family::Serif),
    };
    ResolvedFonts {
        body: fallback(family, false, false),
        bold: fallback(family, true, false),
        italic: fallback(family, false, true),
        bold_italic: fallback(family, true, true),
        family_label: builtin_label(key).unwrap_or("Serif").to_string(),
    }
}

/// Built-in serif with a label that explains why the chosen custom font is absent.
fn serif_fallback() -> ResolvedFonts {
    ResolvedFonts { family_label: UNAVAILABLE_LABEL.to_string(), ..builtin("serif") }
}

fn custom_label(entry: &CustomFont) -> String {
    let name = entry.name.trim();
    if name.is_empty() { DEFAULT_CUSTOM_NAME.to_string() } else { name.to_string() }
}

/// Resolve the selected family for EPUB layout. Never fails: falls back to the
/// built-in serif (with a helpful label) if a custom file is missing/corrupt.
pub fn resolve(settings: &FontSettings, data_dir: &Path) -> ResolvedFonts {
    if let Some(key) = builtin_key(&settings.family) {
        return builtin(key);
    }
    // Anything else is a custom reference, with or without the "custom:" prefix.
    let id = settings.family.strip_prefix("custom:").unwrap_or(&settings.family);
    let Some(entry) = settings.custom.iter().find(|f| !id.is_empty() && f.id == id) else {
        return serif_fallback();
    };
    let Some(face) = load_custom(entry, data_dir) else {
        return serif_fallback();
    };
    // A custom font supplies all four roles; its single face is shared.
    ResolvedFonts {
        body: face.clone(),
        bold: face.clone(),
        italic: face.clone(),
        bold_italic: face,
        family_label: custom_label(entry),
    }
}

/// Friendly label for a family key without touching the filesystem.
#[allow(dead_code)]
pub fn display_name(family: &str, settings: &FontSettings) -> String {
    if let Some(label) = builtin_label(family) {
        return label.to_string();
    }
    let id = family.strip_prefix("custom:").unwrap_or(family);
    match settings.custom.iter().find(|f| f.id == id) {
        Some(entry) => custom_label(entry),
        None => "Serif".to_string(),
    }
}

/// Load a stored custom font, strictly from inside `<data_dir>/fonts/`.
fn load_custom(entry: &CustomFont, data_dir: &Path) -> Option<FontArc> {
    let name = safe_file_name(&entry.file)?;
    // Canonicalise the managed folder, then the file, so symlinks escaping it
    // are rejected as well as traversal in the stored name.
    let fonts_dir = std::fs::canonicalize(data_dir.join("fonts")).ok()?;
    let path = std::fs::canonicalize(fonts_dir.join(name)).ok()?;
    if !path.starts_with(&fonts_dir) || !path.is_file() {
        return None;
    }
    if std::fs::metadata(&path).ok()?.len() > MAX_FONT_BYTES {
        return None;
    }
    FontArc::try_from_vec(std::fs::read(&path).ok()?).ok()
}

/// Import a `.ttf`/`.otf` font into `<data_dir>/fonts/`, add or update its
/// entry and select it. Settings are only changed after the copy is written, so
/// on any error they stay exactly as they were. The caller persists settings and
/// triggers a reflow.
pub fn import_font(source: &Path, settings: &mut FontSettings, data_dir: &Path) -> Result<CustomFont, String> {
    let src = std::fs::canonicalize(source).map_err(|e| format!("Cannot open font file \"{}\": {e}", source.display()))?;
    if !src.is_file() {
        return Err(format!("\"{}\" is not a file. Choose a .ttf or .otf font file.", source.display()));
    }
    let ext = src.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default();
    if ext != "ttf" && ext != "otf" {
        return Err(unsupported_format(&ext));
    }
    let len = std::fs::metadata(&src).map_err(|e| format!("Cannot read font file \"{}\": {e}", source.display()))?.len();
    if len > MAX_FONT_BYTES {
        let mb = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
        return Err(format!("Font file is too large ({:.1} MB). The maximum size is {:.0} MB.", mb(len), mb(MAX_FONT_BYTES)));
    }
    let bytes = std::fs::read(&src).map_err(|e| format!("Cannot read font file \"{}\": {e}", source.display()))?;
    if bytes.is_empty() {
        return Err(format!("\"{}\" is empty, so it is not a valid font.", source.display()));
    }
    // Parse a throwaway copy before touching the filesystem or the settings.
    FontArc::try_from_vec(bytes.clone()).map_err(|_| {
        format!("\"{}\" is not a valid TrueType or OpenType font. The file may be damaged or in an unsupported format.", source.display())
    })?;

    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let name = friendly_name(stem);
    let fonts_dir = data_dir.join("fonts");
    let hash = fnv1a_32(&bytes);
    let base = id_base(stem);
    let mut id = format!("{base}_{hash:08x}");
    let mut suffix = 2u32;
    while id_conflicts(&id, &bytes, settings, &fonts_dir) {
        id = format!("{base}_{hash:08x}_{suffix}");
        suffix += 1;
    }
    let file = format!("{id}.{ext}");
    std::fs::create_dir_all(&fonts_dir).map_err(|e| format!("Cannot create fonts folder \"{}\": {e}", fonts_dir.display()))?;
    atomic_write(&fonts_dir.join(&file), &bytes).map_err(|e| format!("Cannot save the font file: {e}"))?;

    let entry = CustomFont { id, name, file };
    let old_file = match settings.custom.iter_mut().find(|f| f.id == entry.id) {
        Some(slot) => std::mem::replace(slot, entry.clone()).file,
        None => {
            settings.custom.push(entry.clone());
            String::new()
        }
    };
    settings.family = format!("custom:{}", entry.id);
    // When the same face was re-imported under another extension, drop the
    // superseded copy only if nothing else references it.
    if !old_file.is_empty() && old_file != entry.file && !settings.custom.iter().any(|f| f.file == old_file) {
        if let Some(old_name) = safe_file_name(&old_file) {
            let _ = std::fs::remove_file(fonts_dir.join(old_name));
        }
    }
    Ok(entry)
}

/// Remove a custom font entry and its copied file inside `<data_dir>/fonts/`
/// only. Never touches the user's original file. Removing an entry that is
/// already gone succeeds; if the currently selected family used it, selection
/// falls back to built-in serif.
pub fn remove_font(id: &str, settings: &mut FontSettings, data_dir: &Path) -> Result<(), String> {
    let id = if settings.custom.iter().any(|f| f.id == id) { id } else { id.strip_prefix("custom:").unwrap_or(id) };
    let Some(pos) = settings.custom.iter().position(|f| f.id == id) else {
        // Repair a dangling selection even when the entry itself is already gone.
        if selects(&settings.family, id) {
            settings.family = "serif".to_string();
        }
        return Ok(());
    };
    let file = settings.custom[pos].file.clone();
    if let Some(name) = safe_file_name(&file) {
        let path = data_dir.join("fonts").join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot remove font file \"{}\": {e}", path.display())),
        }
    }
    settings.custom.remove(pos);
    if selects(&settings.family, id) {
        settings.family = "serif".to_string();
    }
    Ok(())
}

/// Whether `family` refers to the custom font `id` (either spelling).
fn selects(family: &str, id: &str) -> bool {
    family.strip_prefix("custom:") == Some(id) || (family == id && builtin_key(family).is_none())
}

/// A custom entry identifies its copy by a single plain file name: reject path
/// separators, drive/stream colons, `..`, absolute/prefix forms, trailing dots
/// or spaces, control characters and Windows device names.
fn safe_file_name(file: &str) -> Option<&str> {
    if file.is_empty()
        || file.contains(['/', '\\', ':', '\0'])
        || file.contains("..")
        || file.trim() != file
        || file.ends_with('.')
        || file.chars().any(char::is_control)
    {
        return None;
    }
    let stem = file.split('.').next().unwrap_or(file).to_ascii_uppercase();
    let numbered_device = (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && matches!(stem.as_bytes()[3], b'1'..=b'9');
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered_device {
        return None;
    }
    let mut parts = Path::new(file).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(name)), None) if name.to_str() == Some(file) => Some(file),
        _ => None,
    }
}

fn unsupported_format(ext: &str) -> String {
    match ext {
        "ttc" => "TrueType Collections (.ttc) are not supported. Choose a single .ttf or .otf font file.".to_string(),
        "woff" | "woff2" => format!("Web fonts (.{ext}) are not supported. Choose an installed .ttf or .otf font file instead."),
        "" => "Unsupported font file: it has no .ttf or .otf extension. Choose a .ttf or .otf font file.".to_string(),
        other => format!("Unsupported font file type \".{other}\". Choose a .ttf or .otf font file."),
    }
}

/// File stem -> friendly name: `_`/`-` become spaces, whitespace is collapsed.
fn friendly_name(stem: &str) -> String {
    let spaced: String = stem.chars().map(|c| if c == '_' || c == '-' { ' ' } else { c }).collect();
    let cleaned = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() { DEFAULT_CUSTOM_NAME.to_string() } else { cleaned }
}

/// File stem -> lowercase ASCII slug for ids (at most 32 characters).
fn id_base(stem: &str) -> String {
    let mut base = String::new();
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
        } else if !base.is_empty() && !base.ends_with('_') {
            base.push('_');
        }
    }
    let trimmed = base.trim_end_matches('_');
    let short: String = trimmed.chars().take(32).collect();
    let short = short.trim_end_matches('_');
    if short.is_empty() { "font".to_string() } else { short.to_string() }
}

/// FNV-1a (32-bit) content hash; only used to derive a short stable id suffix.
fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// Whether a content-addressed id is already used by a *different* valid face.
/// Identical bytes reuse the id, and a missing/damaged stored copy is treated as
/// repairable by the same id so re-importing a font fixes it instead of
/// duplicating the entry. Only a genuine hash collision earns a numeric suffix.
fn id_conflicts(id: &str, bytes: &[u8], settings: &FontSettings, fonts_dir: &Path) -> bool {
    let Some(entry) = settings.custom.iter().find(|f| f.id == id) else {
        return false;
    };
    let Some(name) = safe_file_name(&entry.file) else {
        return true;
    };
    match std::fs::read(fonts_dir.join(name)) {
        Ok(existing) if existing == bytes => false,
        // Readable but not the same bytes: a different valid face is a real
        // collision; garbage means the stored copy is damaged and repairable.
        Ok(existing) => FontArc::try_from_vec(existing).is_ok(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ab_glyph::Font;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT_TEMP: AtomicU32 = AtomicU32::new(0);

    /// Self-cleaning unique directory under the OS temp folder.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("ketab-fonts-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path { &self.0 }
        fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    fn usable(face: &FontArc) -> bool {
        face.units_per_em().is_some_and(|u| u > 0.0) && face.glyph_id('A').0 != 0
    }

    fn all_usable(r: &ResolvedFonts) -> bool {
        usable(&r.body) && usable(&r.bold) && usable(&r.italic) && usable(&r.bold_italic)
    }

    #[test]
    fn builtins_resolve_with_labels_and_usable_faces() {
        fn assert_traits<T: Send + Sync + Clone>() {}
        assert_traits::<ResolvedFonts>();
        let dir = TempDir::new("builtin");
        let mut s = FontSettings::default();
        assert_eq!(display_name("serif", &s), "Serif");
        assert_eq!(display_name("sans", &s), "Sans Serif");
        assert_eq!(display_name("mono", &s), "Monospace");
        assert_eq!(display_name("unknown", &s), "Serif");
        assert_eq!(display_name("custom:missing", &s), "Serif");
        for (key, label) in BUILTIN_FONTS {
            s.family = key.to_string();
            let r = resolve(&s, dir.path());
            assert_eq!(r.family_label, label);
            assert!(all_usable(&r), "{key} must provide usable faces for all four roles");
            assert_eq!(display_name(key, &s), label);
            assert!(all_usable(&r.clone()));
        }
    }

    #[test]
    fn import_real_font_copies_selects_and_resolves() {
        let dir = TempDir::new("import");
        let data = dir.path().join("data");
        let src = dir.write("My_Test-Font.ttf", epaint_default_fonts::UBUNTU_LIGHT);
        let mut s = FontSettings::default();
        let font = import_font(&src, &mut s, &data).expect("valid TTF imports");
        assert!(font.id.starts_with("my_test_font_") && font.id.len() == "my_test_font_".len() + 8, "id = {}", font.id);
        assert!(font.id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
        assert_eq!(font.name, "My Test Font");
        assert_eq!(font.file, format!("{}.ttf", font.id));
        assert_eq!(s.family, format!("custom:{}", font.id));
        assert_eq!(s.custom, vec![font.clone()]);
        let copied = data.join("fonts").join(&font.file);
        assert_eq!(std::fs::read(&copied).unwrap(), epaint_default_fonts::UBUNTU_LIGHT);
        assert_eq!(std::fs::read_dir(data.join("fonts")).unwrap().count(), 1, "no stray temp files");
        assert_eq!(display_name(&s.family, &s), "My Test Font");
        assert_eq!(display_name(&font.id, &s), "My Test Font");
        let r = resolve(&s, &data);
        assert_eq!(r.family_label, "My Test Font");
        assert!(all_usable(&r));
        // Bare ids are tolerated as well as the "custom:" form.
        s.family = font.id.clone();
        assert_eq!(resolve(&s, &data).family_label, "My Test Font");
    }

    #[test]
    fn importing_same_font_twice_dedupes_and_repairs_copy() {
        let dir = TempDir::new("dedupe");
        let data = dir.path().join("data");
        let src = dir.write("Repeat Font.ttf", epaint_default_fonts::UBUNTU_LIGHT);
        let mut s = FontSettings::default();
        let first = import_font(&src, &mut s, &data).unwrap();
        let second = import_font(&src, &mut s, &data).unwrap();
        assert_eq!(first, second);
        assert_eq!(s.custom, vec![first.clone()]);
        assert_eq!(s.family, format!("custom:{}", first.id));
        // A damaged copy is repaired by importing the same file again.
        let copied = data.join("fonts").join(&first.file);
        std::fs::write(&copied, b"damaged").unwrap();
        let third = import_font(&src, &mut s, &data).unwrap();
        assert_eq!(third.id, first.id);
        assert_eq!(s.custom, vec![first.clone()]);
        assert_eq!(std::fs::read(&copied).unwrap(), epaint_default_fonts::UBUNTU_LIGHT);
        assert_eq!(std::fs::read_dir(data.join("fonts")).unwrap().count(), 1);
        assert_eq!(resolve(&s, &data).family_label, "Repeat Font");
    }

    #[test]
    fn distinct_faces_and_extensions_are_handled() {
        let dir = TempDir::new("distinct");
        let data = dir.path().join("data");
        let mut s = FontSettings::default();
        let a = dir.write("a/Book.ttf", epaint_default_fonts::UBUNTU_LIGHT);
        let b = dir.write("b/Book.ttf", epaint_default_fonts::HACK_REGULAR);
        let first = import_font(&a, &mut s, &data).unwrap();
        let second = import_font(&b, &mut s, &data).unwrap();
        assert_eq!((first.name.as_str(), second.name.as_str()), ("Book", "Book"));
        assert_ne!(first.id, second.id, "different bytes must never share an id");
        assert_eq!(s.custom.len(), 2);
        assert_eq!(s.family, format!("custom:{}", second.id), "import selects the new font");
        assert!(all_usable(&resolve(&s, &data)));
        // Selecting the first font by its own id resolves its own copy.
        s.family = format!("custom:{}", first.id);
        assert!(all_usable(&resolve(&s, &data)));
        // Uppercase extensions are accepted and normalised; .otf is accepted too.
        let upper = dir.write("shout.TTF", epaint_default_fonts::UBUNTU_LIGHT);
        let up = import_font(&upper, &mut s, &data).unwrap();
        assert_eq!(up.name, "shout");
        assert_eq!(up.file, format!("{}.ttf", up.id));
        let otf = dir.write("OpenType.otf", epaint_default_fonts::UBUNTU_LIGHT);
        let o = import_font(&otf, &mut s, &data).unwrap();
        assert_eq!(o.name, "OpenType");
        assert_eq!(o.file, format!("{}.otf", o.id));
        assert_eq!(s.custom.len(), 4);
        assert_eq!(resolve(&s, &data).family_label, "OpenType");
    }

    #[test]
    fn invalid_imports_leave_settings_and_fonts_dir_untouched() {
        let dir = TempDir::new("invalid");
        let data = dir.path().join("data");
        let mut s = FontSettings::default();
        s.custom.push(CustomFont { id: "keep".into(), name: "Keep".into(), file: "keep.ttf".into() });
        let before = s.clone();

        let corrupt = dir.write("corrupt.ttf", b"definitely not a font");
        let err = import_font(&corrupt, &mut s, &data).unwrap_err();
        assert!(err.contains("not a valid"), "unexpected message: {err}");
        let empty = dir.write("empty.otf", b"");
        let err = import_font(&empty, &mut s, &data).unwrap_err();
        assert!(err.to_lowercase().contains("empty"), "unexpected message: {err}");

        // Valid font bytes behind an unsupported name must still be rejected.
        for (name, needle) in [
            ("collection.ttc", ".ttc"),
            ("web.woff", ".woff"),
            ("web.woff2", ".woff2"),
            ("notes.txt", ".txt"),
            ("noext", ".ttf"),
        ] {
            let path = dir.write(name, epaint_default_fonts::UBUNTU_LIGHT);
            let err = import_font(&path, &mut s, &data).unwrap_err();
            assert!(err.contains(needle), "{name}: unexpected message: {err}");
        }
        let folder = dir.path().join("folder.ttf");
        std::fs::create_dir_all(&folder).unwrap();
        assert!(import_font(&folder, &mut s, &data).is_err(), "directories are not fonts");
        assert!(import_font(&dir.path().join("missing.ttf"), &mut s, &data).is_err());

        let huge = dir.path().join("huge.ttf");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(MAX_FONT_BYTES + 1).unwrap();
        drop(file);
        let err = import_font(&huge, &mut s, &data).unwrap_err();
        assert!(err.contains("too large"), "unexpected message: {err}");

        assert_eq!(s, before, "failed imports must not change settings");
        assert!(!data.join("fonts").exists(), "failed imports must not create or copy files");
    }

    #[test]
    fn remove_deletes_only_copied_file_and_resets_selection() {
        let dir = TempDir::new("remove");
        let data = dir.path().join("data");
        let src_a = dir.write("src/First_Book.ttf", epaint_default_fonts::UBUNTU_LIGHT);
        let src_b = dir.write("src/Second-Font.otf", epaint_default_fonts::HACK_REGULAR);
        let mut s = FontSettings::default();
        let a = import_font(&src_a, &mut s, &data).unwrap();
        let b = import_font(&src_b, &mut s, &data).unwrap();
        assert_eq!(b.name, "Second Font");

        // Removing a non-selected font keeps the current selection.
        remove_font(&a.id, &mut s, &data).unwrap();
        assert!(!data.join("fonts").join(&a.file).exists());
        assert!(src_a.is_file(), "the user's source file must never be deleted");
        assert_eq!(s.custom, vec![b.clone()]);
        assert_eq!(s.family, format!("custom:{}", b.id));

        // Removing the selected font falls back to serif; its copy is deleted.
        remove_font(&b.id, &mut s, &data).unwrap();
        assert!(s.custom.is_empty());
        assert_eq!(s.family, "serif");
        assert!(!data.join("fonts").join(&b.file).exists());
        assert!(src_b.is_file());
        assert_eq!(resolve(&s, &data).family_label, "Serif");
        remove_font(&b.id, &mut s, &data).expect("removing a missing entry is idempotent");
        assert!(std::fs::read_dir(data.join("fonts")).unwrap().next().is_none());
    }

    #[test]
    fn remove_ignores_a_missing_copy() {
        let dir = TempDir::new("missing");
        let data = dir.path().join("data");
        let src = dir.write("Gone.ttf", epaint_default_fonts::UBUNTU_LIGHT);
        let mut s = FontSettings::default();
        let f = import_font(&src, &mut s, &data).unwrap();
        std::fs::remove_file(data.join("fonts").join(&f.file)).unwrap();
        remove_font(&f.id, &mut s, &data).expect("a missing copy is not an error");
        assert!(s.custom.is_empty());
        assert_eq!(s.family, "serif");
    }

    #[test]
    fn unsafe_or_damaged_entries_fall_back_and_never_delete_outside_fonts() {
        let dir = TempDir::new("unsafe");
        let data = dir.path().join("data");
        let outside = dir.write("outside.ttf", epaint_default_fonts::UBUNTU_LIGHT);
        let outside_before = std::fs::read(&outside).unwrap();
        let data_root_copy = data.join("outside.ttf");
        std::fs::create_dir_all(data.join("fonts").join("sub")).unwrap();
        std::fs::write(&data_root_copy, b"not in fonts").unwrap();
        std::fs::write(data.join("fonts").join("broken.ttf"), b"not a font").unwrap();
        std::fs::write(data.join("fonts").join("sub").join("nested.ttf"), b"nested").unwrap();
        let abs = outside.to_string_lossy().into_owned();

        let entries = [
            ("dotdot", "../outside.ttf"),
            ("winsep", "..\\outside.ttf"),
            ("nested", "sub/nested.ttf"),
            ("backslash", "sub\\nested.ttf"),
            ("absolute", abs.as_str()),
            ("datadir", "outside.ttf"),
            ("missing", "gone.ttf"),
            ("broken", "broken.ttf"),
        ];
        let mut s = FontSettings::default();
        for (id, file) in entries {
            s.custom.push(CustomFont { id: id.into(), name: format!("Name {id}"), file: file.into() });
        }
        for (id, _) in entries {
            s.family = format!("custom:{id}");
            assert_eq!(display_name(&s.family, &s), format!("Name {id}"));
            let r = resolve(&s, &data);
            assert_eq!(r.family_label, "Serif (custom font unavailable)", "{id} must fall back");
            assert!(all_usable(&r), "{id}: fallback faces must be usable");
            remove_font(id, &mut s, &data).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert_eq!(s.family, "serif", "removing the selected entry resets the family");
        }
        assert!(s.custom.is_empty());
        assert_eq!(std::fs::read(&outside).unwrap(), outside_before, "file outside the data dir must survive");
        assert_eq!(std::fs::read(&data_root_copy).unwrap(), b"not in fonts", "only <data>/fonts is managed");
        assert!(data.join("fonts").join("sub").join("nested.ttf").is_file(), "unsafe stored names must not delete anything");
        assert!(!data.join("fonts").join("broken.ttf").exists(), "the safely stored broken copy is removed");
        assert_eq!(resolve(&s, &data).family_label, "Serif");
    }
}
