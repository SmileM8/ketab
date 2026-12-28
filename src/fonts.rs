//! Font catalogue and resolution for reflowable (EPUB) books.
//!
//! Built-in families come in two tiers:
//!
//! * **Generic** (`serif`, `sans`, `mono`) reuse the PDF engine's cached system
//!   font lookup, exactly as before.
//! * **Bundled reading fonts** ([`BUNDLED_FONTS`]) ship inside the executable as
//!   pre-compressed assets from `assets/fonts/`, so they look identical on every
//!   Windows PC without installing anything or accessing the network. Each family
//!   carries four distinct static faces (regular, bold, italic, bold italic):
//!   `ab_glyph` does not apply variable-font axes, so real static instances are
//!   required for `<b>`, `<i>` and `<b><i>` to render as designed.
//!
//! Embedded faces are stored as raw DEFLATE streams and inflated lazily, at most
//! once per face for the lifetime of the process ([`OnceLock`]); resolving an
//! already-used family only clones a few [`FontArc`]s (reference-count bumps).
//! Generic and bundled resolution never touch the filesystem.
//!
//! User fonts are validated once at import time, copied into `<data dir>/fonts/`
//! and resolved for all four typographic roles with their single face. There is
//! no global mutable settings state here: the caller owns the settings, persists
//! them after a successful import/removal and reflows when the selection changes.

use ab_glyph::FontArc;
use crate::pdf::font::{fallback, Family};
use crate::settings::{atomic_write, CustomFont, FontSettings};
use std::io::Read;
use std::path::{Component, Path};
use std::sync::OnceLock;

/// The three generic built-ins resolved from the platform's system fonts.
pub const GENERIC_FONTS: [(&str, &str); 3] = [("serif", "Serif"), ("sans", "Sans Serif"), ("mono", "Monospace")];

/// Ordered roles of every [`BundledFont`]: regular, bold, italic, bold italic.
pub const FACE_ROLES: [&str; 4] = ["regular", "bold", "italic", "bold-italic"];

/// All built-in family keys and the labels shown to the user, in selector order:
/// the generic families first, then every bundled family in catalogue order.
///
/// This is the single source of truth for both font selectors,
/// `FontSettings::clamp`, imported-font collision checks and saved note/bookmark
/// typography. The first [`GENERIC_FONTS`]`.len()` entries are the generic keys;
/// keep the rest in step with [`BUNDLED_FONTS`] (checked by unit tests).
pub const BUILTIN_FONTS: [(&str, &str); 10] = [
    ("serif", "Serif"),
    ("sans", "Sans Serif"),
    ("mono", "Monospace"),
    ("lora", "Lora"),
    ("literata", "Literata"),
    ("eb-garamond", "EB Garamond"),
    ("merriweather", "Merriweather"),
    ("inter", "Inter"),
    ("opensans", "Open Sans"),
    ("atkinson", "Atkinson Hyperlegible"),
];

/// One curated reading family embedded in Ketab.
pub struct BundledFont {
    /// Stable key stored in `FontSettings::family` and saved typography.
    pub key: &'static str,
    /// Family name shown in the font selectors.
    pub label: &'static str,
    /// Type category used for grouping and captions: `"Serif"` or `"Sans Serif"`.
    pub category: &'static str,
    /// One-line description of the family's reading character.
    pub blurb: &'static str,
    /// Regular, bold, italic and bold italic assets in [`FACE_ROLES`] order.
    /// Each asset is a bundled face container: a 4-byte little-endian inflated
    /// length followed by a raw DEFLATE stream of the upstream static TTF.
    faces: [&'static [u8]; 4],
}

/// Curated popular open-source reading families bundled with Ketab, in selector
/// order (serifs first, then sans-serifs). All are SIL OFL 1.1; see
/// `assets/fonts/README.md` and `assets/fonts/licenses/` for upstream
/// provenance and the exact licence texts.
pub static BUNDLED_FONTS: [BundledFont; 7] = [
    BundledFont {
        key: "lora",
        label: "Lora",
        category: "Serif",
        blurb: "Contemporary serif with calligraphic warmth",
        faces: [
            include_bytes!("../assets/fonts/lora/regular.deflate"),
            include_bytes!("../assets/fonts/lora/bold.deflate"),
            include_bytes!("../assets/fonts/lora/italic.deflate"),
            include_bytes!("../assets/fonts/lora/bold-italic.deflate"),
        ],
    },
    BundledFont {
        key: "literata",
        label: "Literata",
        category: "Serif",
        blurb: "Long-form reading serif designed for screens",
        faces: [
            include_bytes!("../assets/fonts/literata/regular.deflate"),
            include_bytes!("../assets/fonts/literata/bold.deflate"),
            include_bytes!("../assets/fonts/literata/italic.deflate"),
            include_bytes!("../assets/fonts/literata/bold-italic.deflate"),
        ],
    },
    BundledFont {
        key: "eb-garamond",
        label: "EB Garamond",
        category: "Serif",
        blurb: "Graceful old-style Garamond revival",
        faces: [
            include_bytes!("../assets/fonts/eb-garamond/regular.deflate"),
            include_bytes!("../assets/fonts/eb-garamond/bold.deflate"),
            include_bytes!("../assets/fonts/eb-garamond/italic.deflate"),
            include_bytes!("../assets/fonts/eb-garamond/bold-italic.deflate"),
        ],
    },
    BundledFont {
        key: "merriweather",
        label: "Merriweather",
        category: "Serif",
        blurb: "Sturdy screen serif with a generous x-height",
        faces: [
            include_bytes!("../assets/fonts/merriweather/regular.deflate"),
            include_bytes!("../assets/fonts/merriweather/bold.deflate"),
            include_bytes!("../assets/fonts/merriweather/italic.deflate"),
            include_bytes!("../assets/fonts/merriweather/bold-italic.deflate"),
        ],
    },
    BundledFont {
        key: "inter",
        label: "Inter",
        category: "Sans Serif",
        blurb: "Crisp, versatile sans tuned for screens",
        faces: [
            include_bytes!("../assets/fonts/inter/regular.deflate"),
            include_bytes!("../assets/fonts/inter/bold.deflate"),
            include_bytes!("../assets/fonts/inter/italic.deflate"),
            include_bytes!("../assets/fonts/inter/bold-italic.deflate"),
        ],
    },
    BundledFont {
        key: "opensans",
        label: "Open Sans",
        category: "Sans Serif",
        blurb: "Friendly humanist sans with open letterforms",
        faces: [
            include_bytes!("../assets/fonts/opensans/regular.deflate"),
            include_bytes!("../assets/fonts/opensans/bold.deflate"),
            include_bytes!("../assets/fonts/opensans/italic.deflate"),
            include_bytes!("../assets/fonts/opensans/bold-italic.deflate"),
        ],
    },
    BundledFont {
        key: "atkinson",
        label: "Atkinson Hyperlegible",
        category: "Sans Serif",
        blurb: "High-clarity sans built for low-vision readers",
        faces: [
            include_bytes!("../assets/fonts/atkinson/regular.deflate"),
            include_bytes!("../assets/fonts/atkinson/bold.deflate"),
            include_bytes!("../assets/fonts/atkinson/italic.deflate"),
            include_bytes!("../assets/fonts/atkinson/bold-italic.deflate"),
        ],
    },
];

/// One lazily decoded cache slot per bundled face (family index × role index).
/// `None` records a failed decode so damaged data is never inflated again.
static BUNDLED_CACHE: [OnceLock<Option<FontArc>>; BUNDLED_FONTS.len() * FACE_ROLES.len()] =
    [const { OnceLock::new() }; BUNDLED_FONTS.len() * FACE_ROLES.len()];

#[cfg(test)]
static BUNDLED_DECODES: [std::sync::atomic::AtomicU32; BUNDLED_FONTS.len() * FACE_ROLES.len()] =
    [const { std::sync::atomic::AtomicU32::new(0) }; BUNDLED_FONTS.len() * FACE_ROLES.len()];

/// Upper bound for one inflated bundled face. The largest shipped face is well
/// under 1 MB; this only guards the allocation against a corrupted length field.
const MAX_BUNDLED_FACE_BYTES: usize = 16 * 1024 * 1024;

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
    /// "Serif", "Sans Serif", "Monospace", a bundled family name such as "Lora",
    /// the custom font's friendly name, or a serif fallback label when a custom
    /// or bundled font cannot be loaded.
    pub family_label: String,
}

fn bundled_index(key: &str) -> Option<usize> {
    BUNDLED_FONTS.iter().position(|entry| entry.key == key)
}

/// True for every built-in family key: the three generic families plus every
/// bundled reading family. Custom references (`"custom:<id>"`) are never built-in.
pub fn is_builtin_key(key: &str) -> bool {
    BUILTIN_FONTS.iter().any(|(builtin, _)| *builtin == key)
}

/// Catalogue metadata for a bundled family key, or `None` for any other key.
pub fn bundled(key: &str) -> Option<&'static BundledFont> {
    bundled_index(key).map(|index| &BUNDLED_FONTS[index])
}

/// Label of any built-in family without touching the filesystem or decoding faces.
pub fn builtin_label(key: &str) -> Option<&'static str> {
    BUILTIN_FONTS.iter().find(|(k, _)| *k == key).map(|(_, label)| *label)
}

fn builtin_key(family: &str) -> Option<&'static str> {
    BUILTIN_FONTS.iter().find(|(key, _)| *key == family).map(|(key, _)| *key)
}

/// Resolve one of the three generic families through the PDF engine's cache.
fn generic_builtin(key: &str) -> ResolvedFonts {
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

/// Inflate one bundled face container: a 4-byte little-endian uncompressed
/// length followed by a raw DEFLATE stream. Returns the TTF bytes only when the
/// declared length is sane and the stream produces exactly that many bytes.
fn inflate_face(asset: &[u8]) -> Option<Vec<u8>> {
    let (header, payload) = asset.split_at_checked(4)?;
    let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if len == 0 || len > MAX_BUNDLED_FACE_BYTES || payload.is_empty() {
        return None;
    }
    // Read at most one byte past the declared size: a stream that expands
    // further cannot match, so corrupt input never inflates without bound.
    let mut raw = Vec::with_capacity(len);
    let mut decoder = flate2::read::DeflateDecoder::new(payload).take((len + 1) as u64);
    decoder.read_to_end(&mut raw).ok()?;
    (raw.len() == len).then_some(raw)
}

/// Inflate and parse one bundled face from its embedded container.
fn decode_face(asset: &[u8]) -> Option<FontArc> {
    FontArc::try_from_vec(inflate_face(asset)?).ok()
}

/// Return the cached face for `family`/`role`, inflating and parsing it at most
/// once for the lifetime of the process. Cloning the returned `FontArc` only
/// increments its reference count; the TTF bytes are shared, never copied.
fn bundled_face(family: usize, role: usize) -> Option<FontArc> {
    let index = family * FACE_ROLES.len() + role;
    let decoded = BUNDLED_CACHE[index].get_or_init(|| {
        #[cfg(test)]
        BUNDLED_DECODES[index].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        decode_face(BUNDLED_FONTS[family].faces[role])
    });
    decoded.clone()
}

/// Serif fallback used when a bundled family cannot be decoded. A shipped build
/// never hits this branch (the embedded assets are verified by tests), but a
/// damaged binary degrades to a readable serif instead of panicking.
fn bundled_unavailable(name: &str) -> ResolvedFonts {
    ResolvedFonts { family_label: format!("Serif ({name} font unavailable)"), ..generic_builtin("serif") }
}

/// Resolve a bundled reading family from its lazily inflated embedded faces.
fn bundled_builtin(index: usize) -> ResolvedFonts {
    let entry = &BUNDLED_FONTS[index];
    let (Some(body), Some(bold), Some(italic), Some(bold_italic)) = (
        bundled_face(index, 0),
        bundled_face(index, 1),
        bundled_face(index, 2),
        bundled_face(index, 3),
    ) else {
        return bundled_unavailable(entry.label);
    };
    ResolvedFonts { body, bold, italic, bold_italic, family_label: entry.label.to_string() }
}

/// Resolve one of the built-in families: generic system families through the
/// PDF engine's cache, or a bundled reading family from its embedded assets.
fn builtin(key: &str) -> ResolvedFonts {
    match bundled_index(key) {
        Some(index) => bundled_builtin(index),
        None => generic_builtin(key),
    }
}

/// Built-in serif with a label that explains why the chosen custom font is absent.
fn serif_fallback() -> ResolvedFonts {
    ResolvedFonts { family_label: UNAVAILABLE_LABEL.to_string(), ..generic_builtin("serif") }
}

fn custom_label(entry: &CustomFont) -> String {
    let name = entry.name.trim();
    if name.is_empty() { DEFAULT_CUSTOM_NAME.to_string() } else { name.to_string() }
}

/// Resolve the selected family for EPUB layout. Never fails: falls back to the
/// built-in serif (with a helpful label) if a custom file is missing/corrupt or
/// an embedded bundled face cannot be decoded.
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
    use ab_glyph::{Font, OutlineCurve};
    use sha2::{Digest, Sha256};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Mutex, MutexGuard};

    static NEXT_TEMP: AtomicU32 = AtomicU32::new(0);
    /// Serialises the tests that inspect the process-wide lazy caches, so their
    /// decode counters are deterministic even when the test harness runs in parallel.
    static BUNDLED_CACHE_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn bundled_cache_guard() -> MutexGuard<'static, ()> {
        BUNDLED_CACHE_TEST_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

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

    fn sha256_hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        let digest = Sha256::digest(bytes);
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            let _ = write!(hex, "{byte:02x}");
        }
        hex
    }

    fn provenance() -> serde_json::Value {
        serde_json::from_str(include_str!("../assets/fonts/provenance.json")).expect("assets/fonts/provenance.json is valid JSON")
    }

    /// Hash of every glyph advance and outline curve for `text`: rendering the
    /// same string in two roles yields different signatures when the faces are
    /// genuinely drawn differently (not the same file or a clone of one face).
    fn outline_signature(face: &FontArc, text: &str) -> [u8; 32] {
        fn point(hasher: &mut Sha256, p: ab_glyph::Point) {
            hasher.update(p.x.to_bits().to_le_bytes());
            hasher.update(p.y.to_bits().to_le_bytes());
        }
        let mut hasher = Sha256::new();
        for ch in text.chars() {
            let glyph = face.glyph_id(ch);
            hasher.update(glyph.0.to_le_bytes());
            hasher.update(face.h_advance_unscaled(glyph).to_bits().to_le_bytes());
            let Some(outline) = face.outline(glyph) else { continue };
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

    fn table<'a>(data: &'a [u8], tag: &[u8; 4]) -> &'a [u8] {
        assert!(data.len() >= 12 && data[..4] == [0, 1, 0, 0], "expected a TrueType sfnt font");
        let num_tables = u16::from_be_bytes([data[4], data[5]]) as usize;
        for index in 0..num_tables {
            let record = 12 + index * 16;
            if &data[record..record + 4] == tag {
                let offset = u32::from_be_bytes(data[record + 8..record + 12].try_into().unwrap()) as usize;
                let length = u32::from_be_bytes(data[record + 12..record + 16].try_into().unwrap()) as usize;
                return &data[offset..offset + length];
            }
        }
        panic!("missing sfnt table {:?}", std::str::from_utf8(tag).unwrap());
    }

    fn be_u16(data: &[u8], offset: usize) -> u16 {
        u16::from_be_bytes([data[offset], data[offset + 1]])
    }

    /// A font's own `name` table string (Windows English record, UTF-16BE).
    fn name_string(data: &[u8], name_id: u16) -> Option<String> {
        let name = table(data, b"name");
        let count = be_u16(name, 2) as usize;
        let storage = be_u16(name, 4) as usize;
        for index in 0..count {
            let record = 6 + index * 12;
            let platform = be_u16(name, record);
            let language = be_u16(name, record + 4);
            let id = be_u16(name, record + 6);
            if platform != 3 || language != 0x0409 || id != name_id {
                continue;
            }
            let length = be_u16(name, record + 8) as usize;
            let offset = storage + be_u16(name, record + 10) as usize;
            let units: Vec<u16> = name[offset..offset + length]
                .chunks_exact(2)
                .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                .collect();
            return char::decode_utf16(units).collect::<Result<String, _>>().ok();
        }
        None
    }

    /// Raw-DEFLATE (max compression) asset container used by the generator.
    fn container(raw: &[u8]) -> Vec<u8> {
        use flate2::write::DeflateEncoder;
        use flate2::Compression;
        use std::io::Write as _;
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(raw).unwrap();
        let payload = encoder.finish().unwrap();
        let mut asset = (raw.len() as u32).to_le_bytes().to_vec();
        asset.extend_from_slice(&payload);
        asset
    }

    #[test]
    fn builtins_resolve_with_labels_and_usable_faces() {
        let _guard = bundled_cache_guard();
        fn assert_traits<T: Send + Sync + Clone>() {}
        assert_traits::<ResolvedFonts>();
        let dir = TempDir::new("builtin");
        let mut s = FontSettings::default();
        assert_eq!(display_name("serif", &s), "Serif");
        assert_eq!(display_name("sans", &s), "Sans Serif");
        assert_eq!(display_name("mono", &s), "Monospace");
        assert_eq!(display_name("unknown", &s), "Serif");
        assert_eq!(display_name("custom:missing", &s), "Serif");
        // One catalogue drives both font selectors and settings validation:
        // the three generic keys stay first, followed by every bundled family.
        assert_eq!(BUILTIN_FONTS.len(), GENERIC_FONTS.len() + BUNDLED_FONTS.len());
        assert_eq!(BUILTIN_FONTS[..GENERIC_FONTS.len()], GENERIC_FONTS);
        for (index, entry) in BUNDLED_FONTS.iter().enumerate() {
            assert_eq!(BUILTIN_FONTS[GENERIC_FONTS.len() + index], (entry.key, entry.label));
        }
        for (key, label) in GENERIC_FONTS {
            assert_eq!(BUILTIN_FONTS.iter().filter(|(k, _)| *k == key).count(), 1);
            assert_eq!(builtin_label(key), Some(label));
            assert!(is_builtin_key(key));
        }
        for entry in &BUNDLED_FONTS {
            assert_eq!(builtin_label(entry.key), Some(entry.label));
            assert!(is_builtin_key(entry.key));
            assert_eq!(bundled(entry.key).map(|found| found.key), Some(entry.key));
        }
        assert!(!is_builtin_key("lora_12345678"));
        assert!(!is_builtin_key("custom:lora"));
        assert!(!is_builtin_key("Lora"));
        assert!(bundled("custom:lora").is_none());
        for (key, label) in BUILTIN_FONTS {
            s.family = key.to_string();
            let r = resolve(&s, dir.path());
            assert_eq!(r.family_label, label);
            assert!(all_usable(&r), "{key} must provide usable faces for all four roles");
            assert_eq!(display_name(key, &s), label);
            assert!(all_usable(&r.clone()));
            if bundled(key).is_some() {
                // End-to-end through `resolve`: bold, italic and bold-italic
                // are the family's real distinct faces, not clones of body.
                let signatures = [&r.body, &r.bold, &r.italic, &r.bold_italic]
                    .map(|face| outline_signature(face, "Bold Italic Hamburgefonstiv"));
                for a in 0..signatures.len() {
                    for b in a + 1..signatures.len() {
                        assert_ne!(signatures[a], signatures[b], "{key}: roles {a} and {b} must render differently");
                    }
                }
            }
        }
    }

    #[test]
    fn bundled_catalogue_is_curated_unique_and_matches_provenance() {
        // Seven popular OFL families: four serifs and three sans-serifs, each
        // with a distinct, specific reading character.
        assert_eq!(BUNDLED_FONTS.len(), 7);
        let labels: Vec<&str> = BUNDLED_FONTS.iter().map(|entry| entry.label).collect();
        assert_eq!(labels, ["Lora", "Literata", "EB Garamond", "Merriweather", "Inter", "Open Sans", "Atkinson Hyperlegible"]);
        let keys: Vec<&str> = BUNDLED_FONTS.iter().map(|entry| entry.key).collect();
        assert_eq!(keys, ["lora", "literata", "eb-garamond", "merriweather", "inter", "opensans", "atkinson"]);

        let mut seen_keys = std::collections::HashSet::new();
        let mut seen_labels = std::collections::HashSet::new();
        let mut seen_blurbs = std::collections::HashSet::new();
        let (mut serifs, mut sans) = (0, 0);
        for entry in &BUNDLED_FONTS {
            assert!(seen_keys.insert(entry.key), "duplicate family key {}", entry.key);
            assert!(seen_labels.insert(entry.label), "duplicate family label {}", entry.label);
            assert!(seen_blurbs.insert(entry.blurb), "duplicate blurb for {}", entry.key);
            assert!(
                entry.key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                "{} must be a lowercase slug",
                entry.key
            );
            assert!(!entry.label.trim().is_empty() && entry.label.len() <= 22, "{} label must fit the selectors", entry.key);
            assert!(!entry.blurb.trim().is_empty(), "{} needs a blurb", entry.key);
            match entry.category {
                "Serif" => serifs += 1,
                "Sans Serif" => sans += 1,
                other => panic!("{}: unexpected category {other:?}", entry.key),
            }
            for a in 0..entry.faces.len() {
                assert!(entry.faces[a].len() > 4, "{} {} has no compressed payload", entry.key, FACE_ROLES[a]);
                for b in a + 1..entry.faces.len() {
                    assert_ne!(
                        entry.faces[a], entry.faces[b],
                        "{} {} and {} must be different embedded faces",
                        entry.key, FACE_ROLES[a], FACE_ROLES[b]
                    );
                }
            }
        }
        assert_eq!((serifs, sans), (4, 3), "balanced serif/sans catalogue expected");

        // The generated manifest and the binaries compiled into Ketab agree.
        let doc = provenance();
        let families = doc["families"].as_array().expect("provenance families");
        assert_eq!(families.len(), BUNDLED_FONTS.len());
        let (mut total_raw, mut total_embedded, mut total_faces) = (0usize, 0usize, 0usize);
        for (entry, family) in BUNDLED_FONTS.iter().zip(families) {
            assert_eq!(family["key"], entry.key);
            assert_eq!(family["name"], entry.label);
            assert_eq!(family["category"], entry.category);
            let license = family["license"]["file"].as_str().expect("licence file");
            assert!(license.starts_with("licenses/"), "{} licence path", entry.key);
            let license_path = format!("{}/assets/fonts/{license}", env!("CARGO_MANIFEST_DIR"));
            let license_bytes = std::fs::read(&license_path).unwrap_or_else(|e| panic!("{}: {e}", entry.key));
            assert_eq!(family["license"]["sha256"], sha256_hex(&license_bytes), "{} licence text matches upstream", entry.key);
            let faces = family["faces"].as_array().expect("provenance faces");
            assert_eq!(faces.len(), FACE_ROLES.len());
            let (mut family_raw, mut family_embedded) = (0usize, 0usize);
            for (role, (face_json, asset)) in faces.iter().zip(entry.faces).enumerate() {
                let expected_style = ["Regular", "Bold", "Italic", "Bold Italic"][role];
                let expected_weight = if role == 1 || role == 3 { 700 } else { 400 };
                assert_eq!(face_json["role"], FACE_ROLES[role]);
                assert_eq!(face_json["style"], expected_style);
                assert_eq!(face_json["weight"], expected_weight);
                assert_eq!(face_json["asset"], format!("assets/fonts/{}/{}.deflate", entry.key, FACE_ROLES[role]));
                assert_eq!(face_json["embedded_bytes"].as_u64().unwrap() as usize, asset.len());
                assert_eq!(face_json["deflate_bytes"].as_u64().unwrap() as usize, asset.len() - 4);
                assert_eq!(face_json["asset_sha256"], sha256_hex(asset));
                assert_eq!(face_json["deflate_sha256"], sha256_hex(&asset[4..]));
                let raw = inflate_face(asset).unwrap_or_else(|| panic!("{} {} inflates", entry.key, FACE_ROLES[role]));
                assert_eq!(face_json["raw_bytes"].as_u64().unwrap() as usize, raw.len());
                assert_eq!(face_json["upstream_sha256"], sha256_hex(&raw));
                family_raw += raw.len();
                family_embedded += asset.len();
                total_raw += raw.len();
                total_embedded += asset.len();
                total_faces += 1;
            }
            assert_eq!(family["raw_bytes"].as_u64().unwrap() as usize, family_raw);
            assert_eq!(family["embedded_bytes"].as_u64().unwrap() as usize, family_embedded);
        }
        let totals = &doc["totals"];
        assert_eq!(totals["families"].as_u64().unwrap() as usize, BUNDLED_FONTS.len());
        assert_eq!(totals["faces"].as_u64().unwrap() as usize, total_faces);
        assert_eq!(total_faces, 28);
        assert_eq!(totals["raw_bytes"].as_u64().unwrap() as usize, total_raw);
        assert_eq!(totals["embedded_bytes"].as_u64().unwrap() as usize, total_embedded);
        assert_eq!(totals["deflate_bytes"].as_u64().unwrap() as usize, total_embedded - 4 * total_faces);
        assert_eq!(total_embedded, 3_947_329, "update README size notes if the curated assets change");
        // Every bundled licence text is committed verbatim under assets/fonts/licenses/.
        for name in [
            "Lora-OFL.txt", "Literata-OFL.txt", "EBGaramond-OFL.txt", "Merriweather-OFL.txt",
            "Inter-OFL.txt", "OpenSans-OFL.txt", "AtkinsonHyperlegible-OFL.txt",
        ] {
            let text = std::fs::read_to_string(format!("{}/assets/fonts/licenses/{name}", env!("CARGO_MANIFEST_DIR")))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(text.contains("SIL OPEN FONT LICENSE Version 1.1"), "{name} must contain the OFL 1.1 text");
        }
    }

    #[test]
    fn bundled_assets_inflate_to_valid_fonts_and_reject_damage() {
        for entry in &BUNDLED_FONTS {
            for (role, asset) in entry.faces.iter().enumerate() {
                // Independently inflate the raw DEFLATE payload without the
                // length header or Ketab's bounded decoder.
                let declared = u32::from_le_bytes(asset[..4].try_into().unwrap()) as usize;
                let mut payload = Vec::new();
                flate2::read::DeflateDecoder::new(&asset[4..])
                    .read_to_end(&mut payload)
                    .unwrap_or_else(|e| panic!("{} {}: raw DEFLATE stream: {e}", entry.key, FACE_ROLES[role]));
                assert_eq!(payload.len(), declared);
                let raw = inflate_face(asset).expect("bundled asset inflates");
                assert_eq!(raw, payload);

                let decoded = decode_face(asset).unwrap_or_else(|| panic!("{} {} decodes", entry.key, FACE_ROLES[role]));
                assert!(usable(&decoded), "{} {} must be usable", entry.key, FACE_ROLES[role]);
                assert!(decoded.glyph_count() > 300, "{} {} is a complete font program", entry.key, FACE_ROLES[role]);
                assert_eq!(decoded.units_per_em(), Some(be_u16(table(&raw, b"head"), 18) as f32));
                // The inflated bytes are the exact pinned upstream file.
                let doc = provenance();
                let pinned = doc["families"][BUNDLED_FONTS.iter().position(|f| f.key == entry.key).unwrap()]["faces"][role]["upstream_sha256"]
                    .as_str()
                    .expect("pinned digest");
                assert_eq!(sha256_hex(&raw), pinned, "{} {}", entry.key, FACE_ROLES[role]);
                // Inflating and parsing the same asset again is deterministic.
                assert!(decode_face(asset).is_some(), "decoding is deterministic and repeatable");
            }
        }

        // Valid compressed data that is not a font fails at the parsing step.
        let not_a_font = container(b"this is compressed text, not a TrueType font");
        assert!(inflate_face(&not_a_font).is_some());
        assert!(decode_face(&not_a_font).is_none());

        // Empty, truncated and corrupted containers fail cleanly without panicking.
        let valid = BUNDLED_FONTS[0].faces[0];
        assert!(decode_face(&[]).is_none());
        assert!(decode_face(&[0, 0, 0, 0]).is_none());
        assert!(decode_face(&[1, 0, 0, 0]).is_none(), "header without payload");
        assert!(decode_face(&valid[..3]).is_none());
        assert!(decode_face(&valid[..20]).is_none());
        assert!(decode_face(&valid[..valid.len() - 8]).is_none(), "truncated stream");
        let declared = u32::from_le_bytes(valid[..4].try_into().unwrap());
        for wrong in [declared + 1, declared - 1, 0, u32::MAX] {
            let mut mismatched = valid.to_vec();
            mismatched[..4].copy_from_slice(&wrong.to_le_bytes());
            assert!(inflate_face(&mismatched).is_none(), "declared length {wrong} must be rejected");
        }
        let mut corrupt = valid.to_vec();
        corrupt[12] ^= 0xFF;
        assert!(decode_face(&corrupt).is_none(), "a corrupted compressed stream must be rejected");
    }

    #[test]
    fn bundled_faces_have_real_weights_styles_and_distinct_outlines() {
        let sample = "Hamburgefonstiv 0123456789 — “Italic” & <bold> fi fl";
        for entry in &BUNDLED_FONTS {
            let mut signatures = Vec::new();
            for (role, asset) in entry.faces.iter().enumerate() {
                let raw = inflate_face(asset).unwrap();
                let face = FontArc::try_from_vec(raw.clone()).unwrap();
                let head = table(&raw, b"head");
                let os2 = table(&raw, b"OS/2");
                let post = table(&raw, b"post");
                let weight = be_u16(os2, 4);
                let fs_selection = be_u16(os2, 62);
                let mac_style = be_u16(head, 44);
                let italic_angle = i32::from_be_bytes(post[4..8].try_into().unwrap()) as f32 / 65536.0;
                let (expected_weight, bold, italic, expected_style) = match role {
                    0 => (400, false, false, "Regular"),
                    1 => (700, true, false, "Bold"),
                    2 => (400, false, true, "Italic"),
                    _ => (700, true, true, "Bold Italic"),
                };
                let context = format!("{} {expected_style}", entry.key);
                assert_eq!(weight, expected_weight, "{context}: OS/2 usWeightClass");
                assert_eq!(fs_selection & 0x0020 != 0, bold, "{context}: fsSelection BOLD");
                assert_eq!(mac_style & 0x0001 != 0, bold, "{context}: head.macStyle bold");
                assert_eq!(fs_selection & 0x0001 != 0, italic, "{context}: fsSelection ITALIC");
                assert_eq!(mac_style & 0x0002 != 0, italic, "{context}: head.macStyle italic");
                if italic {
                    assert!(italic_angle < -1.0, "{context}: post.italicAngle must be a real slant, got {italic_angle}");
                } else {
                    assert_eq!(italic_angle, 0.0, "{context}: upright faces have no italic angle");
                }
                // The font's own naming table agrees with the catalogue label.
                assert_eq!(name_string(&raw, 1).as_deref(), Some(entry.label), "{context}: family name");
                assert_eq!(name_string(&raw, 2).as_deref(), Some(expected_style), "{context}: subfamily name");
                signatures.push(outline_signature(&face, sample));
            }
            for a in 0..signatures.len() {
                for b in a + 1..signatures.len() {
                    assert_ne!(
                        signatures[a], signatures[b],
                        "{}: {} and {} must draw the sample with different outlines/advances",
                        entry.key, FACE_ROLES[a], FACE_ROLES[b]
                    );
                }
            }
        }
    }

    #[test]
    fn bundled_faces_cover_latin_reading_text() {
        const BASIC: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 .,;:!?'\"()[]{}&%$#@*+-=/_<>|~^`";
        const WESTERN: &str = "àáâãäåæçèéêëìíîïñòóôõöøùúûüýÿßÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÑÒÓÔÕÖØÙÚÛÜÝŒœ";
        const PUNCTUATION: &str = "“”‘’—–…•·«»€£©®™°±×÷";
        // Central European letters are present in six families; Atkinson
        // Hyperlegible intentionally concentrates on its legibility-focused
        // Latin set and omits these (documented in README limitations).
        const CENTRAL_EUROPEAN: &str = "ŁłŚśŹźŻżČčŠšŽžĆćŃń";
        let required = format!("{BASIC}{WESTERN}{PUNCTUATION}");
        for entry in &BUNDLED_FONTS {
            for (role, asset) in entry.faces.iter().enumerate() {
                let face = decode_face(asset).unwrap();
                for ch in required.chars().filter(|ch| !ch.is_whitespace()) {
                    assert_ne!(
                        face.glyph_id(ch).0, 0,
                        "{} {} ({}) is missing U+{:04X} {ch:?}",
                        entry.key, FACE_ROLES[role], entry.label, ch as u32
                    );
                }
                if entry.key != "atkinson" {
                    for ch in CENTRAL_EUROPEAN.chars() {
                        assert_ne!(
                            face.glyph_id(ch).0, 0,
                            "{} {} ({}) is missing U+{:04X} {ch:?}",
                            entry.key, FACE_ROLES[role], entry.label, ch as u32
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn bundled_resolution_is_lazy_cached_and_keeps_generic_families_independent() {
        let _guard = bundled_cache_guard();
        let dir = TempDir::new("bundled-cache");
        let mut s = FontSettings::default();
        let decode_total = || BUNDLED_DECODES.iter().map(|counter| counter.load(Ordering::Relaxed)).sum::<u32>();

        // Generic built-ins still come from the PDF engine's system cache and
        // never inflate any bundled face.
        let before_generic = decode_total();
        for key in ["serif", "sans", "mono"] {
            s.family = key.to_string();
            let resolved = resolve(&s, dir.path());
            assert_eq!(resolved.family_label, builtin_label(key).unwrap());
            assert!(all_usable(&resolved));
        }
        assert_eq!(decode_total(), before_generic, "generic resolution must not touch bundled assets");

        for (family, entry) in BUNDLED_FONTS.iter().enumerate() {
            let mut prior = [0u32; 4];
            for (role, value) in prior.iter_mut().enumerate() {
                let slot = family * FACE_ROLES.len() + role;
                *value = BUNDLED_DECODES[slot].load(Ordering::Relaxed);
                assert!(*value <= 1, "{} {} decoded more than once", entry.key, FACE_ROLES[role]);
                assert_eq!(BUNDLED_CACHE[slot].get().is_some(), *value == 1, "cache state and decode count agree");
            }
            s.family = entry.key.to_string();
            let first = resolve(&s, dir.path());
            assert_eq!(first.family_label, entry.label);
            assert!(all_usable(&first));
            // First use initialises each still-cold slot exactly once (warm
            // slots from an earlier test stay at one); every role is cached.
            for (role, was) in prior.iter().enumerate() {
                let slot = family * FACE_ROLES.len() + role;
                assert_eq!(BUNDLED_DECODES[slot].load(Ordering::Relaxed), 1, "{} {} after first selection (was {was})", entry.key, FACE_ROLES[role]);
                assert!(BUNDLED_CACHE[slot].get().is_some_and(|cached| cached.is_some()), "{} {} cached", entry.key, FACE_ROLES[role]);
            }
            // Re-resolving and cloning the resolved set returns clones of the
            // same cached faces: no further inflation or parsing happens.
            for _ in 0..8 {
                let again = resolve(&s, dir.path());
                assert_eq!(again.family_label, entry.label);
                assert!(all_usable(&again));
                let cloned = again.clone();
                assert!(all_usable(&cloned));
                for role in 0..FACE_ROLES.len() {
                    let slot = family * FACE_ROLES.len() + role;
                    assert_eq!(BUNDLED_DECODES[slot].load(Ordering::Relaxed), 1, "{} {} must stay cached", entry.key, FACE_ROLES[role]);
                }
            }
        }
        // After visiting every family the shared cache holds exactly one
        // decoded face per slot: 28 decodes total, regardless of repeated use.
        assert_eq!(decode_total(), (BUNDLED_FONTS.len() * FACE_ROLES.len()) as u32);
        assert!(BUNDLED_CACHE.iter().all(|slot| slot.get().is_some_and(|cached| cached.is_some())));

        // `decode_face` itself is a pure helper: it bypasses the shared cache
        // (the benchmark uses it to time fresh inflations).
        let before = decode_total();
        assert!(decode_face(BUNDLED_FONTS[0].faces[0]).is_some());
        assert_eq!(decode_total(), before);
    }

    #[test]
    fn bundled_keys_cannot_be_shadowed_by_custom_ids() {
        let _guard = bundled_cache_guard();
        let dir = TempDir::new("bundled-collision");
        let data = dir.path().join("data");
        let source = dir.write("My-Lora.ttf", epaint_default_fonts::UBUNTU_LIGHT);
        let entry = CustomFont { id: "lora".into(), name: "My Imported Lora".into(), file: "lora.ttf".into() };
        let mut s = FontSettings::default();
        s.custom.push(entry.clone());
        std::fs::create_dir_all(data.join("fonts")).unwrap();
        std::fs::write(data.join("fonts").join(&entry.file), epaint_default_fonts::UBUNTU_LIGHT).unwrap();
        assert_eq!(BUNDLED_FONTS[0].key, "lora");
        let sample = "Hamburgefonstiv";

        // The bare key always selects the bundled four-face family, even when a
        // custom entry has the same id and is installed and valid.
        s.family = "lora".into();
        s.clamp();
        assert_eq!(s.family, "lora", "a bundled key validates without any custom entry");
        assert_eq!(display_name("lora", &s), "Lora");
        let bundled_fonts = resolve(&s, &data);
        assert_eq!(bundled_fonts.family_label, "Lora");
        assert!(all_usable(&bundled_fonts));
        let bundled_body = outline_signature(&bundled_fonts.body, sample);
        assert_ne!(bundled_body, outline_signature(&bundled_fonts.bold, sample), "bundled Lora has a real bold face");
        assert_ne!(bundled_body, outline_signature(&bundled_fonts.italic, sample), "bundled Lora has a real italic face");
        assert_ne!(bundled_body, outline_signature(&bundled_fonts.bold_italic, sample));

        // Only the explicit "custom:" form selects the imported single face.
        s.family = "custom:lora".into();
        s.clamp();
        assert_eq!(s.family, "custom:lora");
        assert_eq!(display_name("custom:lora", &s), "My Imported Lora");
        let imported = resolve(&s, &data);
        assert_eq!(imported.family_label, "My Imported Lora");
        assert!(all_usable(&imported));
        let imported_body = outline_signature(&imported.body, sample);
        assert_eq!(imported_body, outline_signature(&imported.bold, sample), "custom fonts still share one face for all roles");
        assert_eq!(imported_body, outline_signature(&imported.italic, sample));
        assert_eq!(imported_body, outline_signature(&imported.bold_italic, sample));
        assert_ne!(imported_body, bundled_body, "custom:lora resolves the imported file, not bundled Lora");

        // Removing the custom "lora" entry while the bundled family is
        // selected must not reset or disturb the bundled selection.
        s.family = "lora".into();
        remove_font("lora", &mut s, &data).unwrap();
        assert!(s.custom.is_empty());
        assert_eq!(s.family, "lora");
        assert_eq!(resolve(&s, &data).family_label, "Lora");

        // Restore the entry, select it explicitly, and remove it by either spelling.
        s.custom.push(entry);
        std::fs::write(data.join("fonts").join("lora.ttf"), epaint_default_fonts::UBUNTU_LIGHT).unwrap();
        s.family = "custom:lora".into();
        remove_font("custom:lora", &mut s, &data).unwrap();
        assert!(s.custom.is_empty());
        assert_eq!(s.family, "serif", "removing the selected custom font falls back to serif");
        assert!(!data.join("fonts").join("lora.ttf").exists());
        assert!(source.is_file(), "import originals are never touched");

        // A dangling custom:lora does not fall through to the bundled family.
        let mut dangling = FontSettings { family: "custom:lora".into(), ..Default::default() };
        dangling.clamp();
        assert_eq!(dangling.family, "serif");
        assert_eq!(resolve(&dangling, &data).family_label, "Serif");
        // Built-in keys are exact, lowercase and space-free.
        for bad in ["Lora", "lora ", " eb-garamond", "open-sans", "ebgaramond", "custom:atkinson"] {
            let mut unknown = FontSettings { family: bad.into(), ..Default::default() };
            unknown.clamp();
            assert_eq!(unknown.family, "serif", "{bad:?} must not select a built-in family");
        }
    }

    #[test]
    #[ignore = "manual benchmark: cargo test --offline -- --ignored --nocapture bench_bundled_decode"]
    fn bench_bundled_decode() {
        use std::time::Instant;
        let mut total_compressed = 0usize;
        let mut total_raw = 0usize;
        let mut total_first_load_ms = 0.0f64;
        println!("{:<22} {:>8} {:>9} {:>10} {:>10} {:>10} {:>10}", "family", "embedded", "raw", "reg ms", "bold ms", "ital ms", "bi ms");
        for entry in &BUNDLED_FONTS {
            let mut per_role = [0.0f64; 4];
            let mut raw_bytes = 0usize;
            let mut embedded_bytes = 0usize;
            for (role, asset) in entry.faces.iter().enumerate() {
                embedded_bytes += asset.len();
                raw_bytes += inflate_face(asset).unwrap().len();
                let mut samples = Vec::new();
                for _ in 0..15 {
                    let started = Instant::now();
                    let face = decode_face(asset).expect("bundled face decodes");
                    std::hint::black_box(face.glyph_id('A'));
                    samples.push(started.elapsed().as_secs_f64() * 1000.0);
                }
                samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
                per_role[role] = samples[samples.len() / 2];
            }
            let family_ms = per_role.iter().sum::<f64>();
            total_compressed += embedded_bytes;
            total_raw += raw_bytes;
            total_first_load_ms += family_ms;
            println!(
                "{:<22} {:>8} {:>9} {:>10.2} {:>10.2} {:>10.2} {:>10.2}",
                entry.key, embedded_bytes, raw_bytes, per_role[0], per_role[1], per_role[2], per_role[3]
            );
        }
        println!(
            "total embedded {total_compressed} bytes ({:.2} MiB), raw {total_raw} bytes ({:.2} MiB), ratio {:.1}%",
            total_compressed as f64 / (1024.0 * 1024.0),
            total_raw as f64 / (1024.0 * 1024.0),
            100.0 * total_compressed as f64 / total_raw as f64
        );
        // Median cold inflation+parse of all four faces of a family, from the table above.
        println!("sum of per-face median decode times (one family first load): {total_first_load_ms:.2} ms");
        // Steady-state cost of selecting an already-used family: four OnceLock
        // lookups, four FontArc clones and the label allocation, no inflation.
        let warm = FontSettings { family: "atkinson".into(), ..Default::default() };
        let _ = resolve(&warm, Path::new("."));
        let iterations = 10_000u32;
        let started = Instant::now();
        for _ in 0..iterations {
            let resolved = std::hint::black_box(resolve(std::hint::black_box(&warm), Path::new(".")));
            std::hint::black_box(resolved.body.glyph_id('A'));
        }
        let warm_us = started.elapsed().as_secs_f64() * 1e6 / iterations as f64;
        println!("warm resolve (Atkinson Hyperlegible, 4 cached faces, no I/O): {warm_us:.3} us/call");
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
