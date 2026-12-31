//! Font catalogue and resolution for reflowable (EPUB) books.
//!
//! Families come in three tiers:
//!
//! * **Generic** (`serif`, `sans`, `mono`) reuse the PDF engine's cached system
//!   font lookup, exactly as before.
//! * **Optional reading fonts** ([`OPTIONAL_FONTS`]) are popular open-source
//!   families that the user can download on demand from Ketab's pinned public
//!   asset commit ([`FONT_SOURCE_BASE`]). Nothing from these font programs is
//!   embedded in the executable: this module only carries a few hundred bytes per
//!   family of catalogue metadata (name, description, expected asset sizes and
//!   SHA-256 digests). Downloaded faces are verified, stored under
//!   `<data_dir>/fonts/optional/<key>/<role>.deflate`, and then work completely
//!   offline. Each family has four distinct static faces (regular, bold, italic,
//!   bold italic): `ab_glyph` does not apply variable-font axes, so real static
//!   instances are required for `<b>`, `<i>` and `<b><i>` to render as designed.
//! * **User fonts** are validated once at import time, copied into
//!   `<data dir>/fonts/` and resolved for all four typographic roles with their
//!   single face.
//!
//! Optional keys stay valid in settings and saved note/bookmark typography even
//! before their files are installed; resolving such a key falls back to the
//! generic serif with a label that explains why. Installed families are decoded
//! from the local verified `.deflate` files into `FontArc`s and cached per
//! process, so resolution after the first selection is purely in-memory. There
//! is no global mutable settings state here: the caller owns the settings,
//! persists them after a successful import/removal/download and reflows when the
//! selection changes.

use crate::pdf::font::{fallback, Family};
use crate::settings::{atomic_write, CustomFont, FontSettings};
use ab_glyph::FontArc;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The three generic built-ins resolved from the platform's system fonts.
pub const GENERIC_FONTS: [(&str, &str); 3] = [
    ("serif", "Serif"),
    ("sans", "Sans Serif"),
    ("mono", "Monospace"),
];

/// Ordered roles of every [`OptionalFont`]: regular, bold, italic, bold italic.
pub const FACE_ROLES: [&str; 4] = ["regular", "bold", "italic", "bold-italic"];

/// Immutable public Ketab commit that hosts the controlled font downloads under
/// `assets/fonts/`. Ordinary releases never move this pin; updating the font
/// catalogue means publishing a new commit and updating this constant together
/// with the expected sizes and SHA-256 digests in [`OPTIONAL_FONTS`].
#[allow(dead_code)] // Public pin kept for documentation/tests; FONT_SOURCE_BASE embeds the same commit.
pub const FONT_SOURCE_COMMIT: &str = "dfd7dd4d2551efd9bc9ecb652f75bce7b787c144";

/// HTTPS base for optional font downloads: raw GitHub content at the immutable
/// commit above. No releases, tags, branches or mutable mirrors are consulted.
pub const FONT_SOURCE_BASE: &str =
    "https://raw.githubusercontent.com/SmileM8/ketab/dfd7dd4d2551efd9bc9ecb652f75bce7b787c144/assets/fonts";

/// All built-in family keys and the labels shown to the user, in selector order:
/// the generic keys first, then every optional family in catalogue order.
///
/// This is the single source of truth for both font selectors,
/// `FontSettings::clamp`, imported-font collision checks and saved note/bookmark
/// typography. Optional keys are accepted even while their files are not
/// installed (for example during a download or after a data-folder change), so
/// `FontSettings::clamp` must not drop them; resolution falls back gracefully
/// when the files are absent. The first [`GENERIC_FONTS`]`.len()` entries are
/// the generic keys; keep the rest in step with [`OPTIONAL_FONTS`] (checked by
/// unit tests).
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

/// One static face in the optional catalogue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OptionalFace {
    /// Exact size in bytes of the raw-DEFLATE asset container.
    pub bytes: usize,
    /// Lower-case hex SHA-256 of that container, as served from [`FONT_SOURCE_BASE`].
    pub sha256: &'static str,
}

/// Catalogue metadata for one optional downloadable reading family. This is the
/// only representation of the family in the executable: no font bytes are
/// embedded, only names and the expected size and SHA-256 of each face asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OptionalFont {
    /// Stable key stored in `FontSettings::family` and saved typography.
    pub key: &'static str,
    /// Family name shown in the font selectors.
    pub label: &'static str,
    /// Type category used for grouping and captions: `"Serif"` or `"Sans Serif"`.
    pub category: &'static str,
    /// One-line description of the family's reading character.
    pub blurb: &'static str,
    /// Sum of the four face asset sizes: download progress total and UI size.
    pub download_bytes: usize,
    /// Regular, bold, italic and bold italic assets in [`FACE_ROLES`] order.
    pub faces: [OptionalFace; 4],
}

/// Curated optional reading families, in selector order (serifs first, then
/// sans-serifs). All are SIL OFL 1.1; see `assets/fonts/README.md` and
/// `assets/fonts/licenses/` for upstream provenance and the exact licence texts.
///
/// The sizes and digests below are tied to the assets at [`FONT_SOURCE_COMMIT`];
/// unit tests cross-check them against `assets/fonts/provenance.json` and the
/// repository's asset files.
pub static OPTIONAL_FONTS: [OptionalFont; 7] = [
    OptionalFont {
        key: "lora",
        label: "Lora",
        category: "Serif",
        blurb: "Contemporary serif with calligraphic warmth",
        download_bytes: 411_549,
        faces: [
            OptionalFace {
                bytes: 96_767,
                sha256: "70517be0ff6d421263885bc50600677ebb72d32497eaf1315323f765b88bbae8",
            },
            OptionalFace {
                bytes: 106_120,
                sha256: "e3f192356f100a48d6f4cdbd7af15b5c97cd272dcdf7d3498fe72821e341de6a",
            },
            OptionalFace {
                bytes: 102_860,
                sha256: "f104619bc3006aede6e5d7c951d1c4c74ca4d8e93e33923b21a0fbd5a56cdce4",
            },
            OptionalFace {
                bytes: 105_802,
                sha256: "5eda980f68134d0f695c73b73851d0ee376912bd519477fe72223f43027cda2d",
            },
        ],
    },
    OptionalFont {
        key: "literata",
        label: "Literata",
        category: "Serif",
        blurb: "Long-form reading serif designed for screens",
        download_bytes: 578_278,
        faces: [
            OptionalFace {
                bytes: 138_219,
                sha256: "6e8a37b6c63badfce7cb8b8aa23ec2db6b6c2495f207a735d570c406d111aa6c",
            },
            OptionalFace {
                bytes: 150_093,
                sha256: "00b5c0db905103acab9c9f50afcb0450fa87466654010e5e76d81864a9fe28ee",
            },
            OptionalFace {
                bytes: 138_853,
                sha256: "c844a818a3986880ef27572896bd1aed219a91bcba8aeab12113893055f8f8eb",
            },
            OptionalFace {
                bytes: 151_113,
                sha256: "325a11a667a1a7e1b157ff24e4c8fef00cfb40d3789ed26413b696216fa79db6",
            },
        ],
    },
    OptionalFont {
        key: "eb-garamond",
        label: "EB Garamond",
        category: "Serif",
        blurb: "Graceful old-style Garamond revival",
        download_bytes: 1_246_719,
        faces: [
            OptionalFace {
                bytes: 300_463,
                sha256: "5e9f644cf333486f64097483ee96931a055acb1682693a7c2c6724530aeb9bd2",
            },
            OptionalFace {
                bytes: 333_788,
                sha256: "a5cc620078637b3ae799e5259cc2d1ee40d0d93c798e6efec4e4f98f13560710",
            },
            OptionalFace {
                bytes: 295_361,
                sha256: "057098b88a5b0f05bf869385b207229f57bc391d8d9dd97db699c789036f850d",
            },
            OptionalFace {
                bytes: 317_107,
                sha256: "a73260cbd1c028e501b6280914c96da79363a5d80e32588954ea340d9d3de96c",
            },
        ],
    },
    OptionalFont {
        key: "merriweather",
        label: "Merriweather",
        category: "Serif",
        blurb: "Sturdy screen serif with a generous x-height",
        download_bytes: 423_982,
        faces: [
            OptionalFace {
                bytes: 104_901,
                sha256: "14bbeb3141d01ab108d9648b72f0b9e830047237d788684205c0e5e88c1e0247",
            },
            OptionalFace {
                bytes: 105_133,
                sha256: "e1cb177ae34bbc3a10664c7f6c43c4b1f2a558d36abc0cbbe7dcd43ac711abef",
            },
            OptionalFace {
                bytes: 106_944,
                sha256: "1e76ac5c97b92ddf3142b53d04f86f5964fff9339297d3458387ea2b6efc3bd8",
            },
            OptionalFace {
                bytes: 107_004,
                sha256: "be07463c8a1e8ff328ae54dde84ce06fdf9b6304997dc1354d77a507fd62e254",
            },
        ],
    },
    OptionalFont {
        key: "inter",
        label: "Inter",
        category: "Sans Serif",
        blurb: "Crisp, versatile sans tuned for screens",
        download_bytes: 822_257,
        faces: [
            OptionalFace {
                bytes: 198_564,
                sha256: "9d2bede59c263d91c969d07bc2ebf6c8dc89e19ba1d25777e70c02505c753fba",
            },
            OptionalFace {
                bytes: 203_914,
                sha256: "c7d5aed91cc4fc2bf5e83e27e910623f9abc7ad3296fb6874c21b367455043f8",
            },
            OptionalFace {
                bytes: 207_090,
                sha256: "bf8807193680af73337e3e08da878cf3f98a8d3e53320dc70cbdc5f32d515cd9",
            },
            OptionalFace {
                bytes: 212_689,
                sha256: "6d233698815158a0933c85f76d0eecb4aa65cf6537edf07673ed04729dd123a0",
            },
        ],
    },
    OptionalFont {
        key: "opensans",
        label: "Open Sans",
        category: "Sans Serif",
        blurb: "Friendly humanist sans with open letterforms",
        download_bytes: 341_745,
        faces: [
            OptionalFace {
                bytes: 84_861,
                sha256: "a2b36192b62fe6be94c74fe716ac6ddde4393e129a7c2aaee4026a5331885192",
            },
            OptionalFace {
                bytes: 82_955,
                sha256: "6332ae1c7ec8528a83360b3e3b92a29ba3e889f48c838359aa7b75eebee4c10e",
            },
            OptionalFace {
                bytes: 88_192,
                sha256: "a559a2c21aab6ebc9ea8d6316af7dc4462eaf6e7a7d8c201852770b6d8f19bdf",
            },
            OptionalFace {
                bytes: 85_737,
                sha256: "e3bebcc26250fd1d9a6915ee2954ac7cbe3a3647e999b20154df1db8bb8e22c9",
            },
        ],
    },
    OptionalFont {
        key: "atkinson",
        label: "Atkinson Hyperlegible",
        category: "Sans Serif",
        blurb: "High-clarity sans built for low-vision readers",
        download_bytes: 122_799,
        faces: [
            OptionalFace {
                bytes: 29_336,
                sha256: "cf615fe62c6a3f58979afc3d6a48ecc568b7983fb6f07a356685d98fd0dcb91d",
            },
            OptionalFace {
                bytes: 30_115,
                sha256: "16843eb2fdcb6fd2ad272767078b3e3256ee012cc252a8731e6d2f0e719b32c9",
            },
            OptionalFace {
                bytes: 31_459,
                sha256: "b749791eaf1604c2c6cc0063b45c9a9c082fe658c8a7e28b7bf9121b2120eb50",
            },
            OptionalFace {
                bytes: 31_889,
                sha256: "4956824cdc387d32ee81a7ddb657eca9ba6e8574d5de92732da48d23b5638688",
            },
        ],
    },
];

/// Marker file written inside `<data dir>/fonts/optional/<key>/` as the last
/// step of an install. Its contents pin the exact catalogue version and digests.
const OPTIONAL_MARKER: &str = ".installed";

/// Upper bound for one inflated optional face. The largest shipped face is well
/// under 1 MB; this only guards the allocation against a corrupted length field.
const MAX_OPTIONAL_FACE_BYTES: usize = 16 * 1024 * 1024;

/// Largest single font file accepted by [`import_font`].
const MAX_FONT_BYTES: u64 = 48 * 1024 * 1024;
const UNAVAILABLE_LABEL: &str = "Serif (custom font unavailable)";
const DEFAULT_CUSTOM_NAME: &str = "Custom font";

/// Per-process cache of decoded optional families, keyed by data directory and
/// catalogue index. Only families that were actually resolved from verified
/// local files enter this map; [`remove_optional_font`] and
/// [`store_optional_family`] invalidate the matching entry. `sources` keeps the
/// raw font programs (same order as `faces`) so the shaping engine can apply
/// the font's own OpenType tables without re-reading the downloaded files.
#[derive(Clone)]
struct OptionalFaceSet {
    faces: [FontArc; 4],
    sources: [Arc<[u8]>; 4],
}
static OPTIONAL_FACE_CACHE: Mutex<Option<HashMap<(PathBuf, usize), OptionalFaceSet>>> =
    Mutex::new(None);

/// The faces needed to lay out one book, plus a label for the UI/status line.
#[derive(Clone)]
pub struct ResolvedFonts {
    pub body: FontArc,
    pub bold: FontArc,
    pub italic: FontArc,
    pub bold_italic: FontArc,
    /// Raw font programs (regular, bold, italic, bold-italic) matching the
    /// faces above. The EPUB shaping engine applies these fonts' own OpenType
    /// tables (bidi runs, Arabic/Persian joining, ligatures, marks); the faces
    /// above supply the outlines for exactly the same glyph ids.
    pub sources: [Option<Arc<[u8]>>; 4],
    /// "Serif", "Sans Serif", "Monospace", an optional family name such as
    /// "Lora", the custom font's friendly name, or a serif fallback label that
    /// explains why a custom or optional font cannot currently be loaded.
    pub family_label: String,
}

/// Catalogue index of an optional family key.
pub fn optional_index(key: &str) -> Option<usize> {
    OPTIONAL_FONTS.iter().position(|entry| entry.key == key)
}

/// Catalogue metadata for an optional family key, or `None` for any other key.
pub fn optional(key: &str) -> Option<&'static OptionalFont> {
    optional_index(key).map(|index| &OPTIONAL_FONTS[index])
}

/// True for every built-in family key: the three generic families plus every
/// optional reading family. Custom references (`"custom:<id>"`) are never built-in.
pub fn is_builtin_key(key: &str) -> bool {
    BUILTIN_FONTS.iter().any(|(builtin, _)| *builtin == key)
}

/// Label of any built-in/optional family without touching the filesystem or
/// checking whether the optional files have been downloaded.
pub fn builtin_label(key: &str) -> Option<&'static str> {
    BUILTIN_FONTS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, label)| *label)
}

fn builtin_key(family: &str) -> Option<&'static str> {
    BUILTIN_FONTS
        .iter()
        .find(|(key, _)| *key == family)
        .map(|(key, _)| *key)
}

/// Human-readable download size, e.g. `402 KB`, `1.2 MB`, `3.8 MB`.
pub fn format_size(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes == 0 {
        return "0 KB".to_string();
    }
    if bytes as f64 >= MIB {
        let mb = bytes as f64 / MIB;
        if (mb - mb.round()).abs() < 0.05 {
            format!("{:.0} MB", mb.round())
        } else {
            format!("{:.1} MB", mb)
        }
    } else {
        format!("{} KB", (bytes as f64 / KIB).round().max(1.0) as usize)
    }
}

/// Immutable HTTPS URL for one optional face at [`FONT_SOURCE_COMMIT`].
pub fn optional_face_url(entry: &OptionalFont, role: usize) -> String {
    debug_assert!(role < FACE_ROLES.len());
    format!(
        "{FONT_SOURCE_BASE}/{}/{}.deflate",
        entry.key, FACE_ROLES[role]
    )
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

/// Check an asset against the catalogue's pinned size and SHA-256. Used by the
/// downloader before accepting each face and again by [`store_optional_family`].
pub(crate) fn verify_optional_digest(
    entry: &OptionalFont,
    role: usize,
    bytes: &[u8],
) -> Result<(), String> {
    let Some(face) = entry.faces.get(role) else {
        return Err(format!("unknown face index {role}"));
    };
    if bytes.len() != face.bytes {
        return Err(format!(
            "the {} face did not match the expected size (got {}, expected {} bytes)",
            FACE_ROLES[role],
            bytes.len(),
            face.bytes
        ));
    }
    if sha256_hex(bytes) != face.sha256 {
        return Err(format!(
            "the {} face failed its integrity check",
            FACE_ROLES[role]
        ));
    }
    Ok(())
}

fn optional_root(data_dir: &Path) -> PathBuf {
    data_dir.join("fonts").join("optional")
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| !meta.file_type().is_symlink() && meta.file_type().is_dir())
        .unwrap_or(false)
}

/// The optional root only when `<data dir>/fonts` and `<data dir>/fonts/optional`
/// are ordinary directories, not symlinks/reparse points to somewhere else.
fn checked_optional_root(data_dir: &Path) -> Option<PathBuf> {
    let root = optional_root(data_dir);
    (is_real_dir(&data_dir.join("fonts")) && is_real_dir(&root)).then_some(root)
}

/// Managed directory for one optional family: `<data dir>/fonts/optional/<key>`.
#[allow(dead_code)] // Used by tests and available for diagnostics; production paths are derived internally.
pub fn optional_family_dir(data_dir: &Path, key: &str) -> Option<PathBuf> {
    let entry = optional(key)?;
    Some(optional_root(data_dir).join(entry.key))
}

/// Managed path for one optional face:
/// `<data dir>/fonts/optional/<key>/<role>.deflate`.
#[allow(dead_code)] // Used by tests; production code resolves the same managed path internally.
pub fn optional_face_path(data_dir: &Path, key: &str, role: usize) -> Option<PathBuf> {
    let entry = optional(key)?;
    let role = FACE_ROLES.get(role)?;
    Some(
        optional_root(data_dir)
            .join(entry.key)
            .join(format!("{role}.deflate")),
    )
}

fn install_marker(entry: &OptionalFont) -> String {
    let mut text = format!("ketab-optional-font-v1\n{}\n", entry.key);
    for face in &entry.faces {
        text.push_str(face.sha256);
        text.push('\n');
    }
    text
}

fn installed_in(data_dir: &Path, entry: &OptionalFont) -> bool {
    let Some(root) = checked_optional_root(data_dir) else {
        return false;
    };
    let dir = root.join(entry.key);
    if !is_real_dir(&dir) {
        return false;
    }
    if std::fs::read_to_string(dir.join(OPTIONAL_MARKER))
        .ok()
        .as_deref()
        != Some(install_marker(entry).as_str())
    {
        return false;
    }
    entry.faces.iter().enumerate().all(|(role, face)| {
        let path = dir.join(format!("{}.deflate", FACE_ROLES[role]));
        std::fs::symlink_metadata(&path)
            .map(|meta| meta.file_type().is_file() && meta.len() == face.bytes as u64)
            .unwrap_or(false)
    })
}

/// True when all four faces, the install marker and their expected sizes are
/// present for `key` under `<data dir>/fonts/optional/<key>/`. A partial or
/// failed download never satisfies this check. Full SHA-256 verification of the
/// bytes happens when the family is resolved or reinstalled.
pub fn is_installed(data_dir: &Path, key: &str) -> bool {
    optional(key).is_some_and(|entry| installed_in(data_dir, entry))
}

/// Resolve a managed optional face path, rejecting symlinked roots/folders or
/// files that escape `<data dir>/fonts/optional/`.
fn canonical_optional_face(data_dir: &Path, entry: &OptionalFont, role: usize) -> Option<PathBuf> {
    let root = checked_optional_root(data_dir)?;
    let root = std::fs::canonicalize(root).ok()?;
    let path = std::fs::canonicalize(
        root.join(entry.key)
            .join(format!("{}.deflate", FACE_ROLES[role])),
    )
    .ok()?;
    (path.starts_with(&root) && path.is_file()).then_some(path)
}

/// Inflate one optional face container: a 4-byte little-endian uncompressed
/// length followed by a raw DEFLATE stream. Returns the TTF bytes only when the
/// declared length is sane and the stream produces exactly that many bytes.
fn inflate_face(asset: &[u8]) -> Option<Vec<u8>> {
    let (header, payload) = asset.split_at_checked(4)?;
    let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if len == 0 || len > MAX_OPTIONAL_FACE_BYTES || payload.is_empty() {
        return None;
    }
    // Read at most one byte past the declared size: a stream that expands
    // further cannot match, so corrupt input never inflates without bound.
    let mut raw = Vec::with_capacity(len);
    let mut decoder = flate2::read::DeflateDecoder::new(payload).take((len + 1) as u64);
    decoder.read_to_end(&mut raw).ok()?;
    (raw.len() == len).then_some(raw)
}

/// Inflate and parse one optional face from its raw-DEFLATE container.
fn decode_face(asset: &[u8]) -> Option<FontArc> {
    decode_face_source(asset).map(|(face, _)| face)
}

/// Like [`decode_face`], also returning the inflated font program.
fn decode_face_source(asset: &[u8]) -> Option<(FontArc, Arc<[u8]>)> {
    let raw = inflate_face(asset)?;
    let face = FontArc::try_from_vec(raw.clone()).ok()?;
    let source: Arc<[u8]> = Arc::from(raw);
    Some((face, source))
}

fn optional_cache_get(key: &(PathBuf, usize)) -> Option<OptionalFaceSet> {
    let guard = OPTIONAL_FACE_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.as_ref()?.get(key).cloned()
}

fn optional_cache_insert(key: (PathBuf, usize), faces: OptionalFaceSet) {
    let mut guard = OPTIONAL_FACE_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.get_or_insert_with(HashMap::new).insert(key, faces);
}

/// Drop any in-memory decoded faces for `key` in `data_dir`. Called whenever an
/// optional family is installed or removed so the cache can never serve stale
/// glyphs after the files on disk change.
pub fn invalidate_optional_cache(data_dir: &Path, key: &str) {
    let Some(index) = optional_index(key) else {
        return;
    };
    let mut guard = OPTIONAL_FACE_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(cache) = guard.as_mut() {
        cache.remove(&(data_dir.to_path_buf(), index));
    }
}

#[cfg(test)]
fn optional_cache_contains(data_dir: &Path, key: &str) -> bool {
    let Some(index) = optional_index(key) else {
        return false;
    };
    let guard = OPTIONAL_FACE_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .as_ref()
        .is_some_and(|cache| cache.contains_key(&(data_dir.to_path_buf(), index)))
}

/// Read, verify and decode all four installed faces of an optional family from
/// local storage. Any missing, truncated, tampered or unparsable face rejects
/// the whole family so the caller can fall back cleanly to generic serif.
fn load_optional_family(entry: &OptionalFont, data_dir: &Path) -> Option<OptionalFaceSet> {
    if !installed_in(data_dir, entry) {
        return None;
    }
    let mut faces = Vec::with_capacity(FACE_ROLES.len());
    let mut sources = Vec::with_capacity(FACE_ROLES.len());
    for role in 0..FACE_ROLES.len() {
        let path = canonical_optional_face(data_dir, entry, role)?;
        let bytes = std::fs::read(path).ok()?;
        verify_optional_digest(entry, role, &bytes).ok()?;
        let (face, source) = decode_face_source(&bytes)?;
        faces.push(face);
        sources.push(source);
    }
    Some(OptionalFaceSet {
        faces: faces.try_into().ok()?,
        sources: sources.try_into().ok()?,
    })
}

/// Resolve one of the three generic families through the PDF engine's cache.
fn generic_builtin(key: &str) -> ResolvedFonts {
    let (key, family) = match key {
        "sans" => ("sans", Family::Sans),
        "mono" => ("mono", Family::Mono),
        _ => ("serif", Family::Serif),
    };
    let source = |bold: bool, italic: bool| {
        Some(Arc::<[u8]>::from(crate::pdf::font::fallback_source(
            family, bold, italic,
        )))
    };
    ResolvedFonts {
        body: fallback(family, false, false),
        bold: fallback(family, true, false),
        italic: fallback(family, false, true),
        bold_italic: fallback(family, true, true),
        sources: [
            source(false, false),
            source(true, false),
            source(false, true),
            source(true, true),
        ],
        family_label: builtin_label(key).unwrap_or("Serif").to_string(),
    }
}

/// Resolve an optional family from the verified local files, using the
/// per-process decoded-face cache for repeat selections. Missing files are a
/// normal state (the user has not downloaded the family yet) and never panic.
fn optional_builtin(index: usize, data_dir: &Path) -> ResolvedFonts {
    let entry = &OPTIONAL_FONTS[index];
    let cache_key = (data_dir.to_path_buf(), index);
    if let Some(set) = optional_cache_get(&cache_key) {
        let [body, bold, italic, bold_italic] = set.faces;
        return ResolvedFonts {
            body,
            bold,
            italic,
            bold_italic,
            sources: set.sources.map(Some),
            family_label: entry.label.to_string(),
        };
    }
    let Some(set) = load_optional_family(entry, data_dir) else {
        let label = if is_installed(data_dir, entry.key) {
            format!("Serif ({} font unavailable)", entry.label)
        } else {
            format!("Serif ({} not downloaded)", entry.label)
        };
        return ResolvedFonts {
            family_label: label,
            ..generic_builtin("serif")
        };
    };
    optional_cache_insert(cache_key, set.clone());
    let [body, bold, italic, bold_italic] = set.faces;
    ResolvedFonts {
        body,
        bold,
        italic,
        bold_italic,
        sources: set.sources.map(Some),
        family_label: entry.label.to_string(),
    }
}

/// Resolve one of the catalogue keys: generic system families through the PDF
/// engine's cache, or an optional reading family from local verified files.
fn builtin(key: &str, data_dir: &Path) -> ResolvedFonts {
    match optional_index(key) {
        Some(index) => optional_builtin(index, data_dir),
        None => generic_builtin(key),
    }
}

/// Generic serif with a label that explains why the chosen custom font is absent.
fn serif_fallback() -> ResolvedFonts {
    ResolvedFonts {
        family_label: UNAVAILABLE_LABEL.to_string(),
        ..generic_builtin("serif")
    }
}

fn custom_label(entry: &CustomFont) -> String {
    let name = entry.name.trim();
    if name.is_empty() {
        DEFAULT_CUSTOM_NAME.to_string()
    } else {
        name.to_string()
    }
}

/// Resolve the selected family for EPUB layout. Never fails: falls back to the
/// built-in serif with a helpful label if a custom file is missing/corrupt, an
/// optional family has not been downloaded yet, or its stored files fail
/// verification. Optional families resolve only from local files and never
/// perform network access.
pub fn resolve(settings: &FontSettings, data_dir: &Path) -> ResolvedFonts {
    if let Some(key) = builtin_key(&settings.family) {
        return builtin(key, data_dir);
    }
    // Anything else is a custom reference, with or without the "custom:" prefix.
    let id = settings
        .family
        .strip_prefix("custom:")
        .unwrap_or(&settings.family);
    let Some(entry) = settings
        .custom
        .iter()
        .find(|f| !id.is_empty() && f.id == id)
    else {
        return serif_fallback();
    };
    let Some((face, source)) = load_custom(entry, data_dir) else {
        return serif_fallback();
    };
    // A custom font supplies all four roles; its single face is shared.
    ResolvedFonts {
        body: face.clone(),
        bold: face.clone(),
        italic: face.clone(),
        bold_italic: face,
        sources: [
            Some(source.clone()),
            Some(source.clone()),
            Some(source.clone()),
            Some(source),
        ],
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

/// Temporary staging directory that removes itself unless explicitly disarmed
/// after a successful rename into the managed family folder.
struct StagingGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// Verify and atomically install a downloaded optional family under
/// `<data dir>/fonts/optional/<key>/`. `assets` must hold exactly four face
/// containers in [`FACE_ROLES`] order.
///
/// Every face is checked for its pinned byte length, SHA-256 digest and ability
/// to inflate into an `ab_glyph::FontArc` before anything is written. The four
/// faces and the install marker are then written to a private sibling staging
/// directory and moved into place as one directory rename. Any failure removes
/// the staging directory and leaves no installed family behind; a previous
/// complete copy is only replaced after the new one has been fully staged.
pub fn store_optional_family(data_dir: &Path, key: &str, assets: &[Vec<u8>]) -> Result<(), String> {
    let Some(index) = optional_index(key) else {
        return Err(format!("unknown optional font \"{key}\""));
    };
    let entry = &OPTIONAL_FONTS[index];
    if assets.len() != FACE_ROLES.len() {
        return Err(format!(
            "expected {} faces, got {}",
            FACE_ROLES.len(),
            assets.len()
        ));
    }
    for (role, bytes) in assets.iter().enumerate() {
        verify_optional_digest(entry, role, bytes).map_err(|e| format!("{e}."))?;
        if decode_face(bytes).is_none() {
            return Err(format!(
                "the {} face is not a valid font.",
                FACE_ROLES[role]
            ));
        }
    }

    // Never follow a symlink/reparse point out of the configured data folder.
    let fonts_dir = data_dir.join("fonts");
    match std::fs::symlink_metadata(&fonts_dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_dir() => {
            return Err("the Ketab fonts folder is not a regular folder.".to_string());
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&fonts_dir)
                .map_err(|e| format!("cannot create the fonts folder: {e}"))?;
        }
        Err(e) => return Err(format!("cannot inspect the fonts folder: {e}")),
    }
    let root = fonts_dir.join("optional");
    match std::fs::symlink_metadata(&root) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_dir() => {
            return Err("the optional fonts folder is not a regular folder.".to_string());
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&root)
                .map_err(|e| format!("cannot create the optional fonts folder: {e}"))?;
        }
        Err(e) => return Err(format!("cannot inspect the optional fonts folder: {e}")),
    }
    let final_dir = root.join(entry.key);
    if let Ok(meta) = std::fs::symlink_metadata(&final_dir) {
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(format!(
                "the destination for {} is not a managed folder.",
                entry.label
            ));
        }
    }

    let pid = std::process::id();
    let staging = (0..100u32)
        .find_map(|attempt| {
            let candidate = root.join(format!(".staging-{}-{}-{}", entry.key, pid, attempt));
            match std::fs::create_dir(&candidate) {
                Ok(()) => Some(Ok(candidate)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .ok_or_else(|| format!("cannot allocate a staging folder for {}.", entry.label))?
        .map_err(|e| format!("cannot create a staging folder for {}: {e}", entry.label))?;
    let mut guard = StagingGuard {
        path: staging.clone(),
        armed: true,
    };

    for (role, bytes) in assets.iter().enumerate() {
        atomic_write(
            &staging.join(format!("{}.deflate", FACE_ROLES[role])),
            bytes,
        )
        .map_err(|e| format!("cannot stage the {} face: {e}", FACE_ROLES[role]))?;
    }
    atomic_write(
        &staging.join(OPTIONAL_MARKER),
        install_marker(entry).as_bytes(),
    )
    .map_err(|e| format!("cannot write the install marker: {e}"))?;

    if final_dir.exists() {
        std::fs::remove_dir_all(&final_dir)
            .map_err(|e| format!("cannot replace the existing {} download: {e}", entry.label))?;
    }
    std::fs::rename(&staging, &final_dir)
        .map_err(|e| format!("cannot finish installing {}: {e}", entry.label))?;
    guard.armed = false;
    invalidate_optional_cache(data_dir, entry.key);
    Ok(())
}

/// Remove Ketab's downloaded copy of an optional family. Only the managed
/// `<data dir>/fonts/optional/<key>/` folder is touched; symlinked or
/// unexpected paths are refused. Removing a family that is not installed
/// succeeds (`Ok(false)`) and still drops any cached decoded faces. The caller
/// owns selection fallback and persistence when the removed family was active.
pub fn remove_optional_font(data_dir: &Path, key: &str) -> Result<bool, String> {
    let Some(entry) = optional(key) else {
        return Err(format!("unknown optional font \"{key}\""));
    };
    invalidate_optional_cache(data_dir, entry.key);
    let Some(root) = checked_optional_root(data_dir) else {
        // Either nothing has ever been downloaded or the storage path is not
        // an ordinary directory; never follow an unexpected path to delete it.
        let path = optional_root(data_dir);
        if std::fs::symlink_metadata(&path).is_ok()
            || std::fs::symlink_metadata(data_dir.join("fonts"))
                .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(format!(
                "the downloaded {} font folder is not managed by Ketab.",
                entry.label
            ));
        }
        return Ok(false);
    };
    let dir = root.join(entry.key);
    let meta = match std::fs::symlink_metadata(&dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(format!(
                "cannot inspect the downloaded {} font: {e}",
                entry.label
            ))
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!(
            "the downloaded {} font folder is not managed by Ketab.",
            entry.label
        ));
    }
    let root_canon = std::fs::canonicalize(&root)
        .map_err(|e| format!("cannot resolve the optional fonts folder: {e}"))?;
    let dir_canon = std::fs::canonicalize(&dir).map_err(|e| {
        format!(
            "cannot resolve the downloaded {} font folder: {e}",
            entry.label
        )
    })?;
    if dir_canon.parent() != Some(root_canon.as_path())
        || dir_canon.file_name().and_then(|name| name.to_str()) != Some(entry.key)
    {
        return Err(
            "refusing to remove a folder outside Ketab's optional font storage.".to_string(),
        );
    }
    std::fs::remove_dir_all(&dir_canon)
        .map_err(|e| format!("cannot remove the downloaded {} font: {e}", entry.label))?;
    Ok(true)
}

/// Remove leftover `.staging-*` folders from interrupted downloads. Called once
/// at application start-up, before any download worker exists.
pub fn cleanup_stale_optional_staging(data_dir: &Path) {
    let Some(root) = checked_optional_root(data_dir) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".staging-") && is_real_dir(&entry.path()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Load a stored custom font (and its raw program for shaping), strictly from
/// inside `<data_dir>/fonts/`.
fn load_custom(entry: &CustomFont, data_dir: &Path) -> Option<(FontArc, Arc<[u8]>)> {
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
    let bytes = std::fs::read(&path).ok()?;
    let face = FontArc::try_from_vec(bytes.clone()).ok()?;
    let source: Arc<[u8]> = Arc::from(bytes);
    Some((face, source))
}

/// Import a `.ttf`/`.otf` font into `<data_dir>/fonts/`, add or update its
/// entry and select it. Settings are only changed after the copy is written, so
/// on any error they stay exactly as they were. The caller persists settings and
/// triggers a reflow.
pub fn import_font(
    source: &Path,
    settings: &mut FontSettings,
    data_dir: &Path,
) -> Result<CustomFont, String> {
    let src = std::fs::canonicalize(source)
        .map_err(|e| format!("Cannot open font file \"{}\": {e}", source.display()))?;
    if !src.is_file() {
        return Err(format!(
            "\"{}\" is not a file. Choose a .ttf or .otf font file.",
            source.display()
        ));
    }
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if ext != "ttf" && ext != "otf" {
        return Err(unsupported_format(&ext));
    }
    let len = std::fs::metadata(&src)
        .map_err(|e| format!("Cannot read font file \"{}\": {e}", source.display()))?
        .len();
    if len > MAX_FONT_BYTES {
        let mb = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
        return Err(format!(
            "Font file is too large ({:.1} MB). The maximum size is {:.0} MB.",
            mb(len),
            mb(MAX_FONT_BYTES)
        ));
    }
    let bytes = std::fs::read(&src)
        .map_err(|e| format!("Cannot read font file \"{}\": {e}", source.display()))?;
    if bytes.is_empty() {
        return Err(format!(
            "\"{}\" is empty, so it is not a valid font.",
            source.display()
        ));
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
    std::fs::create_dir_all(&fonts_dir).map_err(|e| {
        format!(
            "Cannot create fonts folder \"{}\": {e}",
            fonts_dir.display()
        )
    })?;
    atomic_write(&fonts_dir.join(&file), &bytes)
        .map_err(|e| format!("Cannot save the font file: {e}"))?;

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
    if !old_file.is_empty()
        && old_file != entry.file
        && !settings.custom.iter().any(|f| f.file == old_file)
    {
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
    let id = if settings.custom.iter().any(|f| f.id == id) {
        id
    } else {
        id.strip_prefix("custom:").unwrap_or(id)
    };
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
            Err(e) => {
                return Err(format!(
                    "Cannot remove font file \"{}\": {e}",
                    path.display()
                ))
            }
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
    let spaced: String = stem
        .chars()
        .map(|c| if c == '_' || c == '-' { ' ' } else { c })
        .collect();
    let cleaned = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        DEFAULT_CUSTOM_NAME.to_string()
    } else {
        cleaned
    }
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
    if short.is_empty() {
        "font".to_string()
    } else {
        short.to_string()
    }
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

    static NEXT_TEMP: AtomicU32 = AtomicU32::new(0);

    /// Self-cleaning unique directory under the OS temp folder.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("ketab-fonts-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
        fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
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
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts/provenance.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        serde_json::from_str(&text).expect("assets/fonts/provenance.json is valid JSON")
    }

    /// Read the four repository asset files for a family from disk. Only unit
    /// tests do this; the application executable never embeds or opens them.
    fn repo_assets(key: &str) -> Vec<Vec<u8>> {
        FACE_ROLES
            .iter()
            .map(|role| {
                let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join(format!("assets/fonts/{key}/{role}.deflate"));
                std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
            })
            .collect()
    }

    fn install_repo_font(data_dir: &Path, key: &str) {
        store_optional_family(data_dir, key, &repo_assets(key))
            .unwrap_or_else(|e| panic!("install fixture {key}: {e}"));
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

    fn table<'a>(data: &'a [u8], tag: &[u8; 4]) -> &'a [u8] {
        assert!(
            data.len() >= 12 && data[..4] == [0, 1, 0, 0],
            "expected a TrueType sfnt font"
        );
        let num_tables = u16::from_be_bytes([data[4], data[5]]) as usize;
        for index in 0..num_tables {
            let record = 12 + index * 16;
            if &data[record..record + 4] == tag {
                let offset =
                    u32::from_be_bytes(data[record + 8..record + 12].try_into().unwrap()) as usize;
                let length =
                    u32::from_be_bytes(data[record + 12..record + 16].try_into().unwrap()) as usize;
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
            return char::decode_utf16(units)
                .collect::<Result<String, _>>()
                .ok();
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
    fn generic_builtins_resolve_with_labels_and_usable_faces() {
        fn assert_traits<T: Send + Sync + Clone>() {}
        assert_traits::<ResolvedFonts>();
        let dir = TempDir::new("generic");
        let mut s = FontSettings::default();
        assert_eq!(display_name("serif", &s), "Serif");
        assert_eq!(display_name("sans", &s), "Sans Serif");
        assert_eq!(display_name("mono", &s), "Monospace");
        assert_eq!(display_name("unknown", &s), "Serif");
        assert_eq!(display_name("custom:missing", &s), "Serif");
        for (key, label) in GENERIC_FONTS {
            s.family = key.to_string();
            let r = resolve(&s, dir.path());
            assert_eq!(r.family_label, label);
            assert!(
                all_usable(&r),
                "generic {key} must provide usable faces for all four roles"
            );
            assert!(all_usable(&r.clone()));
            assert_eq!(display_name(key, &s), label);
            assert_eq!(builtin_label(key), Some(label));
            assert!(is_builtin_key(key));
            assert!(optional(key).is_none());
        }
        // One catalogue drives both font selectors and settings validation: the
        // three generic keys stay first, followed by every optional family.
        assert_eq!(
            BUILTIN_FONTS.len(),
            GENERIC_FONTS.len() + OPTIONAL_FONTS.len()
        );
        assert_eq!(BUILTIN_FONTS[..GENERIC_FONTS.len()], GENERIC_FONTS);
        for (index, entry) in OPTIONAL_FONTS.iter().enumerate() {
            assert_eq!(
                BUILTIN_FONTS[GENERIC_FONTS.len() + index],
                (entry.key, entry.label)
            );
            assert_eq!(builtin_label(entry.key), Some(entry.label));
            assert_eq!(display_name(entry.key, &s), entry.label);
            assert!(is_builtin_key(entry.key));
            assert_eq!(optional(entry.key).map(|found| found.key), Some(entry.key));
            assert_eq!(optional_index(entry.key), Some(index));
        }
        for bad in ["lora_12345678", "custom:lora", "Lora", "bundled", ""] {
            assert!(!is_builtin_key(bad), "{bad:?} must not be a built-in key");
            assert!(optional(bad).is_none());
        }
    }

    #[test]
    fn optional_catalogue_is_curated_unique_and_metadata_only() {
        // Seven popular OFL families: four serifs and three sans-serifs, each
        // with a distinct, specific reading character.
        assert_eq!(OPTIONAL_FONTS.len(), 7);
        let labels: Vec<&str> = OPTIONAL_FONTS.iter().map(|entry| entry.label).collect();
        assert_eq!(
            labels,
            [
                "Lora",
                "Literata",
                "EB Garamond",
                "Merriweather",
                "Inter",
                "Open Sans",
                "Atkinson Hyperlegible"
            ]
        );
        let keys: Vec<&str> = OPTIONAL_FONTS.iter().map(|entry| entry.key).collect();
        assert_eq!(
            keys,
            [
                "lora",
                "literata",
                "eb-garamond",
                "merriweather",
                "inter",
                "opensans",
                "atkinson"
            ]
        );

        let mut seen_keys = std::collections::HashSet::new();
        let mut seen_labels = std::collections::HashSet::new();
        let mut seen_blurbs = std::collections::HashSet::new();
        let (mut serifs, mut sans) = (0, 0);
        let mut total = 0usize;
        let mut hash_chars = 0usize;
        for entry in &OPTIONAL_FONTS {
            assert!(
                seen_keys.insert(entry.key),
                "duplicate family key {}",
                entry.key
            );
            assert!(
                seen_labels.insert(entry.label),
                "duplicate family label {}",
                entry.label
            );
            assert!(
                seen_blurbs.insert(entry.blurb),
                "duplicate blurb for {}",
                entry.key
            );
            assert!(entry
                .key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
            assert!(!entry.label.trim().is_empty() && entry.label.len() <= 22);
            assert!(!entry.blurb.trim().is_empty());
            match entry.category {
                "Serif" => serifs += 1,
                "Sans Serif" => sans += 1,
                other => panic!("{}: unexpected category {other:?}", entry.key),
            }
            let sum: usize = entry.faces.iter().map(|face| face.bytes).sum();
            assert_eq!(
                entry.download_bytes, sum,
                "{} download_bytes must equal the four face sizes",
                entry.key
            );
            assert!(entry.download_bytes > 100_000 && entry.download_bytes < 1_500_000);
            for (role, face) in entry.faces.iter().enumerate() {
                assert!(
                    face.bytes > 4,
                    "{} {} has no payload allowance",
                    entry.key,
                    FACE_ROLES[role]
                );
                assert_eq!(
                    face.sha256.len(),
                    64,
                    "{} {} digest length",
                    entry.key,
                    FACE_ROLES[role]
                );
                assert!(face
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
                hash_chars += face.sha256.len();
                let expected_url = format!(
                    "https://raw.githubusercontent.com/SmileM8/ketab/dfd7dd4d2551efd9bc9ecb652f75bce7b787c144/assets/fonts/{}/{}.deflate",
                    entry.key, FACE_ROLES[role]
                );
                assert_eq!(optional_face_url(entry, role), expected_url);
                assert!(optional_face_url(entry, role).starts_with(FONT_SOURCE_BASE));
                assert!(optional_face_url(entry, role).contains(FONT_SOURCE_COMMIT));
            }
            total += entry.download_bytes;
        }
        assert_eq!(
            (serifs, sans),
            (4, 3),
            "balanced serif/sans catalogue expected"
        );
        assert_eq!(total, 3_947_329);
        assert_eq!(hash_chars, 28 * 64);
        assert_eq!(format_size(0), "0 KB");
        assert_eq!(format_size(122_799), "120 KB");
        assert_eq!(format_size(411_549), "402 KB");
        assert_eq!(format_size(1_246_719), "1.2 MB");
        assert_eq!(format_size(total), "3.8 MB");
        assert_eq!(FONT_SOURCE_BASE, "https://raw.githubusercontent.com/SmileM8/ketab/dfd7dd4d2551efd9bc9ecb652f75bce7b787c144/assets/fonts");
    }

    #[test]
    fn optional_catalogue_matches_provenance_and_repo_assets() {
        let doc = provenance();
        let families = doc["families"].as_array().expect("provenance families");
        assert_eq!(families.len(), OPTIONAL_FONTS.len());
        let (mut total_raw, mut total_embedded, mut total_faces) = (0usize, 0usize, 0usize);
        for (entry, family) in OPTIONAL_FONTS.iter().zip(families) {
            assert_eq!(family["key"], entry.key);
            assert_eq!(family["name"], entry.label);
            assert_eq!(family["category"], entry.category);
            let faces = family["faces"].as_array().expect("provenance faces");
            assert_eq!(faces.len(), FACE_ROLES.len());
            let assets = repo_assets(entry.key);
            let (mut family_raw, mut family_embedded) = (0usize, 0usize);
            for role in 0..FACE_ROLES.len() {
                let face_json = &faces[role];
                let spec = &entry.faces[role];
                let asset = &assets[role];
                assert_eq!(face_json["role"], FACE_ROLES[role]);
                assert_eq!(
                    face_json["asset"],
                    format!("assets/fonts/{}/{}.deflate", entry.key, FACE_ROLES[role])
                );
                assert_eq!(
                    face_json["embedded_bytes"].as_u64().unwrap() as usize,
                    spec.bytes
                );
                assert_eq!(
                    asset.len(),
                    spec.bytes,
                    "{} {} repo asset size",
                    entry.key,
                    FACE_ROLES[role]
                );
                assert_eq!(face_json["asset_sha256"], spec.sha256);
                assert_eq!(
                    sha256_hex(asset),
                    spec.sha256,
                    "{} {} repo asset digest",
                    entry.key,
                    FACE_ROLES[role]
                );
                let raw = inflate_face(asset)
                    .unwrap_or_else(|| panic!("{} {} inflates", entry.key, FACE_ROLES[role]));
                assert_eq!(face_json["raw_bytes"].as_u64().unwrap() as usize, raw.len());
                assert_eq!(face_json["upstream_sha256"], sha256_hex(&raw));
                let decoded = decode_face(asset)
                    .unwrap_or_else(|| panic!("{} {} decodes", entry.key, FACE_ROLES[role]));
                assert!(usable(&decoded) && decoded.glyph_count() > 300);
                family_raw += raw.len();
                family_embedded += asset.len();
                total_raw += raw.len();
                total_embedded += asset.len();
                total_faces += 1;
            }
            assert_eq!(family["raw_bytes"].as_u64().unwrap() as usize, family_raw);
            assert_eq!(
                family["embedded_bytes"].as_u64().unwrap() as usize,
                family_embedded
            );
            assert_eq!(entry.download_bytes, family_embedded);
            let licence_rel = family["license"]["file"].as_str().expect("licence file");
            assert!(licence_rel.starts_with("licenses/"));
            let licence_path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets/fonts")
                .join(licence_rel);
            let licence_bytes = std::fs::read(&licence_path)
                .unwrap_or_else(|e| panic!("{}: {e}", licence_path.display()));
            assert_eq!(family["license"]["sha256"], sha256_hex(&licence_bytes));
            let licence = String::from_utf8(licence_bytes).expect("licence is UTF-8");
            assert!(licence.contains("SIL OPEN FONT LICENSE Version 1.1"));
        }
        let totals = &doc["totals"];
        assert_eq!(
            totals["families"].as_u64().unwrap() as usize,
            OPTIONAL_FONTS.len()
        );
        assert_eq!(totals["faces"].as_u64().unwrap() as usize, total_faces);
        assert_eq!(total_faces, 28);
        assert_eq!(totals["raw_bytes"].as_u64().unwrap() as usize, total_raw);
        assert_eq!(
            totals["embedded_bytes"].as_u64().unwrap() as usize,
            total_embedded
        );
        assert_eq!(total_embedded, 3_947_329);
        assert_eq!(total_raw, 8_265_972);
    }

    #[test]
    fn production_sources_do_not_embed_font_payloads_or_compiled_face_caches() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        // Built from parts so this test's own source does not contain the literals.
        let needles = [
            ["include", "_bytes!"].concat(),
            ["include", "_str!"].concat(),
            ["Once", "Lock"].concat(),
        ];
        for rel in [
            "src/fonts.rs",
            "src/font_download.rs",
            "src/prefs_ui.rs",
            "src/text_settings.rs",
        ] {
            let source = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
            for needle in &needles {
                assert!(
                    !source.contains(needle.as_str()),
                    "{rel} must not contain {needle}"
                );
            }
        }
    }

    #[test]
    fn optional_assets_inflate_to_valid_fonts_and_reject_damage() {
        for entry in &OPTIONAL_FONTS {
            let assets = repo_assets(entry.key);
            for (role, asset) in assets.iter().enumerate() {
                // Independently inflate the raw DEFLATE payload without the
                // length header or Ketab's bounded decoder.
                let declared = u32::from_le_bytes(asset[..4].try_into().unwrap()) as usize;
                let mut payload = Vec::new();
                flate2::read::DeflateDecoder::new(&asset[4..])
                    .read_to_end(&mut payload)
                    .unwrap_or_else(|e| {
                        panic!(
                            "{} {}: raw DEFLATE stream: {e}",
                            entry.key, FACE_ROLES[role]
                        )
                    });
                assert_eq!(payload.len(), declared);
                let raw = inflate_face(asset).expect("optional asset inflates");
                assert_eq!(raw, payload);
                let decoded = decode_face(asset)
                    .unwrap_or_else(|| panic!("{} {} decodes", entry.key, FACE_ROLES[role]));
                assert!(
                    usable(&decoded),
                    "{} {} must be usable",
                    entry.key,
                    FACE_ROLES[role]
                );
                assert!(decoded.glyph_count() > 300);
                assert_eq!(
                    decoded.units_per_em(),
                    Some(be_u16(table(&raw, b"head"), 18) as f32)
                );
                assert!(
                    decode_face(asset).is_some(),
                    "decoding is deterministic and repeatable"
                );
            }
        }
        // Valid compressed data that is not a font fails at the parsing step.
        let not_a_font = container(b"this is compressed text, not a TrueType font");
        assert!(inflate_face(&not_a_font).is_some());
        assert!(decode_face(&not_a_font).is_none());
        // Empty, truncated and corrupted containers fail cleanly without panicking.
        let valid = repo_assets("lora")[0].clone();
        assert!(decode_face(&[]).is_none());
        assert!(decode_face(&[0, 0, 0, 0]).is_none());
        assert!(
            decode_face(&[1, 0, 0, 0]).is_none(),
            "header without payload"
        );
        assert!(decode_face(&valid[..3]).is_none());
        assert!(decode_face(&valid[..20]).is_none());
        assert!(
            decode_face(&valid[..valid.len() - 8]).is_none(),
            "truncated stream"
        );
        let declared = u32::from_le_bytes(valid[..4].try_into().unwrap());
        for wrong in [declared + 1, declared - 1, 0, u32::MAX] {
            let mut mismatched = valid.clone();
            mismatched[..4].copy_from_slice(&wrong.to_le_bytes());
            assert!(
                inflate_face(&mismatched).is_none(),
                "declared length {wrong} must be rejected"
            );
        }
        let mut corrupt = valid.clone();
        corrupt[12] ^= 0xFF;
        assert!(
            decode_face(&corrupt).is_none(),
            "a corrupted compressed stream must be rejected"
        );
    }

    #[test]
    fn optional_faces_have_real_weights_styles_and_distinct_outlines() {
        let sample = "Hamburgefonstiv 0123456789 — “Italic” & <bold> fi fl";
        for entry in &OPTIONAL_FONTS {
            let assets = repo_assets(entry.key);
            let mut signatures = Vec::new();
            for role in 0..FACE_ROLES.len() {
                let raw = inflate_face(&assets[role]).unwrap();
                let face = FontArc::try_from_vec(raw.clone()).unwrap();
                let head = table(&raw, b"head");
                let os2 = table(&raw, b"OS/2");
                let post = table(&raw, b"post");
                let weight = be_u16(os2, 4);
                let fs_selection = be_u16(os2, 62);
                let mac_style = be_u16(head, 44);
                let italic_angle =
                    i32::from_be_bytes(post[4..8].try_into().unwrap()) as f32 / 65536.0;
                let (expected_weight, bold, italic, expected_style) = match role {
                    0 => (400, false, false, "Regular"),
                    1 => (700, true, false, "Bold"),
                    2 => (400, false, true, "Italic"),
                    _ => (700, true, true, "Bold Italic"),
                };
                let context = format!("{} {expected_style}", entry.key);
                assert_eq!(weight, expected_weight, "{context}: OS/2 usWeightClass");
                assert_eq!(
                    fs_selection & 0x0020 != 0,
                    bold,
                    "{context}: fsSelection BOLD"
                );
                assert_eq!(
                    mac_style & 0x0001 != 0,
                    bold,
                    "{context}: head.macStyle bold"
                );
                assert_eq!(
                    fs_selection & 0x0001 != 0,
                    italic,
                    "{context}: fsSelection ITALIC"
                );
                assert_eq!(
                    mac_style & 0x0002 != 0,
                    italic,
                    "{context}: head.macStyle italic"
                );
                if italic {
                    assert!(
                        italic_angle < -1.0,
                        "{context}: post.italicAngle must be a real slant, got {italic_angle}"
                    );
                } else {
                    assert_eq!(
                        italic_angle, 0.0,
                        "{context}: upright faces have no italic angle"
                    );
                }
                assert_eq!(
                    name_string(&raw, 1).as_deref(),
                    Some(entry.label),
                    "{context}: family name"
                );
                assert_eq!(
                    name_string(&raw, 2).as_deref(),
                    Some(expected_style),
                    "{context}: subfamily name"
                );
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
    fn optional_faces_cover_latin_reading_text() {
        const BASIC: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 .,;:!?'\"()[]{}&%$#@*+-=/_<>|~^`";
        const WESTERN: &str = "àáâãäåæçèéêëìíîïñòóôõöøùúûüýÿßÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÑÒÓÔÕÖØÙÚÛÜÝŒœ";
        const PUNCTUATION: &str = "“”‘’—–…•·«»€£©®™°±×÷";
        // Central European letters are present in six families; Atkinson
        // Hyperlegible intentionally concentrates on its legibility-focused
        // Latin set and omits these (documented in README limitations).
        const CENTRAL_EUROPEAN: &str = "ŁłŚśŹźŻżČčŠšŽžĆćŃń";
        let required = format!("{BASIC}{WESTERN}{PUNCTUATION}");
        for entry in &OPTIONAL_FONTS {
            let assets = repo_assets(entry.key);
            for (role, asset) in assets.iter().enumerate() {
                let face = decode_face(asset).unwrap();
                for ch in required.chars().filter(|ch| !ch.is_whitespace()) {
                    assert_ne!(
                        face.glyph_id(ch).0,
                        0,
                        "{} {} ({}) is missing U+{:04X} {ch:?}",
                        entry.key,
                        FACE_ROLES[role],
                        entry.label,
                        ch as u32
                    );
                }
                if entry.key != "atkinson" {
                    for ch in CENTRAL_EUROPEAN.chars() {
                        assert_ne!(
                            face.glyph_id(ch).0,
                            0,
                            "{} {} ({}) is missing U+{:04X} {ch:?}",
                            entry.key,
                            FACE_ROLES[role],
                            entry.label,
                            ch as u32
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn optional_families_fall_back_gracefully_when_missing_or_damaged() {
        let dir = TempDir::new("optional-missing");
        let data = dir.path().join("data");
        let mut s = FontSettings::default();
        for entry in &OPTIONAL_FONTS {
            s.family = entry.key.to_string();
            assert_eq!(
                display_name(entry.key, &s),
                entry.label,
                "catalogue label is available before download"
            );
            let r = resolve(&s, &data);
            assert_eq!(
                r.family_label,
                format!("Serif ({} not downloaded)", entry.label)
            );
            assert!(
                all_usable(&r),
                "fallback serif works while {} is absent",
                entry.key
            );
            assert!(!is_installed(&data, entry.key));
            assert!(!optional_cache_contains(&data, entry.key));
        }
        // Optional keys remain valid persisted selections without files.
        let mut f = FontSettings {
            family: "lora".into(),
            ..Default::default()
        };
        f.clamp();
        assert_eq!(f.family, "lora");

        // Install Lora, then damage one face without changing its size: the
        // size/marker check still passes, but resolving verifies SHA-256 and
        // falls back to serif with the "font unavailable" label.
        let damaged = TempDir::new("optional-damaged");
        let data2 = damaged.path().to_path_buf();
        install_repo_font(&data2, "lora");
        assert!(is_installed(&data2, "lora"));
        let path = optional_face_path(&data2, "lora", 1).unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        std::fs::write(&path, &bytes).unwrap();
        s.family = "lora".into();
        let r = resolve(&s, &data2);
        assert_eq!(r.family_label, "Serif (Lora font unavailable)");
        assert!(all_usable(&r));
        assert!(
            !optional_cache_contains(&data2, "lora"),
            "damaged files must never be cached"
        );

        // A truncated face fails the installed check and reports not downloaded.
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        assert!(!is_installed(&data2, "lora"));
        assert_eq!(
            resolve(&s, &data2).family_label,
            "Serif (Lora not downloaded)"
        );

        // Files without the install marker are not treated as installed.
        install_repo_font(&data2, "lora");
        let marker = optional_family_dir(&data2, "lora")
            .unwrap()
            .join(OPTIONAL_MARKER);
        std::fs::remove_file(&marker).unwrap();
        assert!(!is_installed(&data2, "lora"));
        assert_eq!(
            resolve(&s, &data2).family_label,
            "Serif (Lora not downloaded)"
        );

        // Removing from an unused data folder is a benign no-op; unknown or
        // traversal keys are rejected by every managed operation.
        assert!(!remove_optional_font(&data, "lora").unwrap());
        assert!(remove_optional_font(&data, "../lora").is_err());
        assert!(store_optional_family(&data, "../lora", &[]).is_err());
        assert!(optional_family_dir(&data, "../lora").is_none());
        assert!(optional_face_path(&data, "lora", 9).is_none());
    }

    #[test]
    fn store_optional_family_verifies_before_installing_and_leaves_no_partial_state() {
        let dir = TempDir::new("optional-store");
        let data = dir.path().join("data");
        let root = data.join("fonts").join("optional");
        let assets = repo_assets("atkinson");

        // Unknown keys, traversal, wrong face counts, wrong sizes and tampered
        // bytes are all rejected before any managed folder is created.
        assert!(store_optional_family(&data, "unknown", &assets).is_err());
        assert!(store_optional_family(&data, "../atkinson", &assets).is_err());
        assert!(store_optional_family(&data, "atkinson", &assets[..3]).is_err());
        assert!(
            !data.join("fonts").exists(),
            "rejected inputs must not create storage"
        );
        let mut short = assets.clone();
        short[0].pop();
        let err = store_optional_family(&data, "atkinson", &short).unwrap_err();
        assert!(err.contains("size"), "unexpected error: {err}");
        let mut tampered = assets.clone();
        let last = tampered[2].len() - 1;
        tampered[2][last] ^= 0xFF;
        let err = store_optional_family(&data, "atkinson", &tampered).unwrap_err();
        assert!(err.contains("integrity"), "unexpected error: {err}");
        let err = store_optional_family(&data, "lora", &assets).unwrap_err();
        assert!(
            err.contains("size"),
            "assets for the wrong family must be rejected: {err}"
        );
        assert!(
            !data.join("fonts").exists(),
            "failed validation must not create staging or install folders"
        );

        // Valid install writes exact files at the managed path plus the marker.
        store_optional_family(&data, "atkinson", &assets).unwrap();
        assert!(is_installed(&data, "atkinson"));
        let fam_dir = optional_family_dir(&data, "atkinson").unwrap();
        assert_eq!(fam_dir, root.join("atkinson"));
        for (role, expected) in assets.iter().enumerate() {
            let path = optional_face_path(&data, "atkinson", role).unwrap();
            assert_eq!(path, fam_dir.join(format!("{}.deflate", FACE_ROLES[role])));
            assert_eq!(std::fs::read(&path).unwrap(), *expected);
        }
        assert!(fam_dir.join(OPTIONAL_MARKER).is_file());
        assert!(!std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with(".staging-")));
        assert!(
            !is_installed(&data, "lora"),
            "other families stay not installed"
        );

        // Reinstalling replaces the previous copy cleanly.
        store_optional_family(&data, "atkinson", &assets).unwrap();
        assert!(is_installed(&data, "atkinson"));
        assert!(std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .all(|entry| !entry.file_name().to_string_lossy().starts_with(".staging-")));

        // Startup cleanup removes orphaned staging folders but keeps installed families.
        let stale = root.join(".staging-orphan-1");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("junk"), b"x").unwrap();
        cleanup_stale_optional_staging(&data);
        assert!(!stale.exists());
        assert!(fam_dir.is_dir() && is_installed(&data, "atkinson"));

        // Removing deletes only that family's managed folder.
        assert!(remove_optional_font(&data, "atkinson").unwrap());
        assert!(!fam_dir.exists());
        assert!(!is_installed(&data, "atkinson"));
        assert!(!remove_optional_font(&data, "atkinson").unwrap());
        assert!(remove_optional_font(&data, "unknown").is_err());
    }

    #[test]
    fn installed_optional_fonts_resolve_from_local_files_cache_and_remove_cleanly() {
        let dir = TempDir::new("optional-resolve");
        let data = dir.path().join("data");
        install_repo_font(&data, "lora");
        let mut s = FontSettings::default();
        s.family = "lora".into();
        s.clamp();
        assert!(
            !optional_cache_contains(&data, "lora"),
            "cache starts cold after install"
        );
        let first = resolve(&s, &data);
        assert_eq!(first.family_label, "Lora");
        assert!(all_usable(&first));
        assert!(optional_cache_contains(&data, "lora"));
        let signatures = [&first.body, &first.bold, &first.italic, &first.bold_italic]
            .map(|face| outline_signature(face, "Bold Italic Hamburgefonstiv"));
        for a in 0..signatures.len() {
            for b in a + 1..signatures.len() {
                assert_ne!(
                    signatures[a], signatures[b],
                    "Lora roles {a} and {b} must render differently"
                );
            }
        }
        // Repeat selections are served from the decoded-face cache.
        for _ in 0..4 {
            let again = resolve(&s, &data);
            assert_eq!(again.family_label, "Lora");
            assert!(all_usable(&again));
        }
        // Removing invalidates the cache and deletes local files; the persisted
        // key falls back gracefully until the family is downloaded again.
        assert!(remove_optional_font(&data, "lora").unwrap());
        assert!(!optional_cache_contains(&data, "lora"));
        assert!(!is_installed(&data, "lora"));
        assert!(!data.join("fonts").join("optional").join("lora").exists());
        let missing = resolve(&s, &data);
        assert_eq!(missing.family_label, "Serif (Lora not downloaded)");
        assert!(all_usable(&missing));
        // Reinstalling works in the same process with a fresh decode.
        install_repo_font(&data, "lora");
        let again = resolve(&s, &data);
        assert_eq!(again.family_label, "Lora");
        assert!(all_usable(&again));
        // Families are independent: installing Atkinson does not install Literata.
        install_repo_font(&data, "atkinson");
        s.family = "atkinson".into();
        let atkinson = resolve(&s, &data);
        assert_eq!(atkinson.family_label, "Atkinson Hyperlegible");
        assert!(all_usable(&atkinson));
        assert!(!optional_cache_contains(&data, "literata"));
        assert!(!is_installed(&data, "literata"));
    }

    #[test]
    fn optional_keys_cannot_be_shadowed_by_custom_ids() {
        let dir = TempDir::new("optional-collision");
        let data = dir.path().join("data");
        let source = dir.write("My-Lora.ttf", epaint_default_fonts::UBUNTU_LIGHT);
        let entry = CustomFont {
            id: "lora".into(),
            name: "My Imported Lora".into(),
            file: "lora.ttf".into(),
        };
        let mut s = FontSettings::default();
        s.custom.push(entry.clone());
        std::fs::create_dir_all(data.join("fonts")).unwrap();
        std::fs::write(
            data.join("fonts").join(&entry.file),
            epaint_default_fonts::UBUNTU_LIGHT,
        )
        .unwrap();
        let sample = "Hamburgefonstiv";

        // The bare key always selects the optional built-in family (which needs
        // downloading), never the imported font that happens to share its id.
        s.family = "lora".into();
        s.clamp();
        assert_eq!(s.family, "lora");
        assert_eq!(display_name("lora", &s), "Lora");
        let not_yet = resolve(&s, &data);
        assert_eq!(not_yet.family_label, "Serif (Lora not downloaded)");
        assert!(all_usable(&not_yet));

        // Only the explicit "custom:" form selects the imported single face.
        s.family = "custom:lora".into();
        s.clamp();
        assert_eq!(s.family, "custom:lora");
        assert_eq!(display_name("custom:lora", &s), "My Imported Lora");
        let imported = resolve(&s, &data);
        assert_eq!(imported.family_label, "My Imported Lora");
        assert!(all_usable(&imported));
        let imported_body = outline_signature(&imported.body, sample);
        assert_eq!(
            imported_body,
            outline_signature(&imported.bold, sample),
            "custom fonts share one face for all roles"
        );
        assert_eq!(imported_body, outline_signature(&imported.italic, sample));
        assert_eq!(
            imported_body,
            outline_signature(&imported.bold_italic, sample)
        );

        // Removing the custom "lora" entry while the built-in family is selected
        // must not reset or disturb the built-in selection.
        s.family = "lora".into();
        remove_font("lora", &mut s, &data).unwrap();
        assert!(s.custom.is_empty());
        assert_eq!(s.family, "lora");
        assert_eq!(
            resolve(&s, &data).family_label,
            "Serif (Lora not downloaded)"
        );

        // Once the optional family is installed, the bare key renders its four
        // distinct faces, still different from the imported font's single face.
        install_repo_font(&data, "lora");
        let downloaded = resolve(&s, &data);
        assert_eq!(downloaded.family_label, "Lora");
        assert!(all_usable(&downloaded));
        let body = outline_signature(&downloaded.body, sample);
        assert_ne!(body, outline_signature(&downloaded.bold, sample));
        assert_ne!(body, outline_signature(&downloaded.italic, sample));
        assert_ne!(body, outline_signature(&downloaded.bold_italic, sample));
        assert_ne!(body, imported_body);

        // Restore the import, select it explicitly and remove it by either spelling.
        s.custom.push(entry);
        std::fs::write(
            data.join("fonts").join("lora.ttf"),
            epaint_default_fonts::UBUNTU_LIGHT,
        )
        .unwrap();
        s.family = "custom:lora".into();
        remove_font("custom:lora", &mut s, &data).unwrap();
        assert!(s.custom.is_empty());
        assert_eq!(
            s.family, "serif",
            "removing the selected custom font falls back to serif"
        );
        assert!(!data.join("fonts").join("lora.ttf").exists());
        assert!(source.is_file(), "import originals are never touched");

        // A dangling custom:lora does not fall through to the optional family.
        let mut dangling = FontSettings {
            family: "custom:lora".into(),
            ..Default::default()
        };
        dangling.clamp();
        assert_eq!(dangling.family, "serif");
        assert_eq!(resolve(&dangling, &data).family_label, "Serif");
        // Built-in keys are exact, lowercase and space-free.
        for bad in [
            "Lora",
            "lora ",
            " eb-garamond",
            "open-sans",
            "ebgaramond",
            "custom:atkinson",
        ] {
            let mut unknown = FontSettings {
                family: bad.into(),
                ..Default::default()
            };
            unknown.clamp();
            assert_eq!(
                unknown.family, "serif",
                "{bad:?} must not select a built-in family"
            );
        }
    }

    #[test]
    fn import_real_font_copies_selects_and_resolves() {
        let dir = TempDir::new("import");
        let data = dir.path().join("data");
        let src = dir.write("My_Test-Font.ttf", epaint_default_fonts::UBUNTU_LIGHT);
        let mut s = FontSettings::default();
        let font = import_font(&src, &mut s, &data).expect("valid TTF imports");
        assert!(
            font.id.starts_with("my_test_font_") && font.id.len() == "my_test_font_".len() + 8,
            "id = {}",
            font.id
        );
        assert!(font
            .id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
        assert_eq!(font.name, "My Test Font");
        assert_eq!(font.file, format!("{}.ttf", font.id));
        assert_eq!(s.family, format!("custom:{}", font.id));
        assert_eq!(s.custom, vec![font.clone()]);
        let copied = data.join("fonts").join(&font.file);
        assert_eq!(
            std::fs::read(&copied).unwrap(),
            epaint_default_fonts::UBUNTU_LIGHT
        );
        assert_eq!(
            std::fs::read_dir(data.join("fonts")).unwrap().count(),
            1,
            "no stray temp files"
        );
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
        assert_eq!(
            std::fs::read(&copied).unwrap(),
            epaint_default_fonts::UBUNTU_LIGHT
        );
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
        assert_eq!(
            (first.name.as_str(), second.name.as_str()),
            ("Book", "Book")
        );
        assert_ne!(
            first.id, second.id,
            "different bytes must never share an id"
        );
        assert_eq!(s.custom.len(), 2);
        assert_eq!(
            s.family,
            format!("custom:{}", second.id),
            "import selects the new font"
        );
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
        s.custom.push(CustomFont {
            id: "keep".into(),
            name: "Keep".into(),
            file: "keep.ttf".into(),
        });
        let before = s.clone();

        let corrupt = dir.write("corrupt.ttf", b"definitely not a font");
        let err = import_font(&corrupt, &mut s, &data).unwrap_err();
        assert!(err.contains("not a valid"), "unexpected message: {err}");
        let empty = dir.write("empty.otf", b"");
        let err = import_font(&empty, &mut s, &data).unwrap_err();
        assert!(
            err.to_lowercase().contains("empty"),
            "unexpected message: {err}"
        );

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
        assert!(
            import_font(&folder, &mut s, &data).is_err(),
            "directories are not fonts"
        );
        assert!(import_font(&dir.path().join("missing.ttf"), &mut s, &data).is_err());

        let huge = dir.path().join("huge.ttf");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(MAX_FONT_BYTES + 1).unwrap();
        drop(file);
        let err = import_font(&huge, &mut s, &data).unwrap_err();
        assert!(err.contains("too large"), "unexpected message: {err}");

        assert_eq!(s, before, "failed imports must not change settings");
        assert!(
            !data.join("fonts").exists(),
            "failed imports must not create or copy files"
        );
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
        assert!(
            src_a.is_file(),
            "the user's source file must never be deleted"
        );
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
        assert!(std::fs::read_dir(data.join("fonts"))
            .unwrap()
            .next()
            .is_none());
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
            s.custom.push(CustomFont {
                id: id.into(),
                name: format!("Name {id}"),
                file: file.into(),
            });
        }
        for (id, _) in entries {
            s.family = format!("custom:{id}");
            assert_eq!(display_name(&s.family, &s), format!("Name {id}"));
            let r = resolve(&s, &data);
            assert_eq!(
                r.family_label, "Serif (custom font unavailable)",
                "{id} must fall back"
            );
            assert!(all_usable(&r), "{id}: fallback faces must be usable");
            remove_font(id, &mut s, &data).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert_eq!(
                s.family, "serif",
                "removing the selected entry resets the family"
            );
        }
        assert!(s.custom.is_empty());
        assert_eq!(
            std::fs::read(&outside).unwrap(),
            outside_before,
            "file outside the data dir must survive"
        );
        assert_eq!(
            std::fs::read(&data_root_copy).unwrap(),
            b"not in fonts",
            "only <data>/fonts is managed"
        );
        assert!(
            data.join("fonts").join("sub").join("nested.ttf").is_file(),
            "unsafe stored names must not delete anything"
        );
        assert!(
            !data.join("fonts").join("broken.ttf").exists(),
            "the safely stored broken copy is removed"
        );
        assert_eq!(resolve(&s, &data).family_label, "Serif");
    }
}
