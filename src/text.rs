//! Bidirectional text layout and OpenType shaping for reflowable reading text.
//!
//! The reader draws text from glyph outlines (`ab_glyph`), one glyph at a time,
//! so it cannot rely on the windowing toolkit to shape or order a script. This
//! module supplies the missing text engine:
//!
//! * **Bidi** — [`unicode_bidi`] implements the Unicode Bidirectional Algorithm
//!   (UAX #9). [`TextFonts::resolve_paragraph`] resolves one logical paragraph
//!   (base direction from the text itself, from `dir`, or from alignment) into
//!   characters with resolved embedding levels and shaped glyph runs.
//! * **Shaping** — [`rustybuzz`], a pure-Rust port of HarfBuzz, applies the
//!   selected font's own OpenType tables (`GSUB`, `GPOS`, ...) to each
//!   directional run: Arabic joining forms, lam-alef and other ligatures,
//!   Persian/Urdu letter forms, mark positioning, tatweel and ZWNJ handling.
//!   Latin words are shaped too, so kerning and ligatures match the glyph
//!   positions.
//! * **Font fallback** — a face is only used for a run when its font program
//!   covers every character of that run (and actually joins Arabic script).
//!   When the selected reading font is Latin-only, Arabic/Persian/Hebrew runs
//!   are shaped with deterministic system fallback faces (see
//!   [`system_fallback_face`]); Latin runs keep the selected face.
//! * **Visual order** — [`layout_line`] applies UAX #9 rule L2 to the shaped
//!   runs and spaces of one already-wrapped line, then assigns every visual run
//!   an x position. Right-to-left paragraphs are right-aligned. The same
//!   function is used by fixed EPUB pages and by reflowed Flow columns.
//!
//! Logical text is never reordered. Every shaped glyph keeps the logical
//! character range of its cluster (`cluster_start..cluster_end`, Unicode
//! scalar indices inside the word piece) and every [`PlacedRun`] keeps the
//! logical word index, so search, anchors, selection and copy can keep working
//! on the source text while using [`VisualLayout`] for geometry.
//!
//! Font programs are referenced from [`ShapedRun::face`] / [`PlacedRun::face`].
//! Face ids `0..4` are the style's primary body/bold/italic/bold-italic faces;
//! ids from `4` on are the system fallback faces in [`system_fallback_face`].

use ab_glyph::FontArc;
use rustybuzz::{Direction, Language, UnicodeBuffer};
use std::sync::{Arc, OnceLock};
use unicode_bidi::{Level, ParagraphBidiInfo};
use unicode_script::{Script, UnicodeScript};

/// Number of primary typographic roles: body, bold, italic, bold-italic.
pub const PRIMARY_FACES: usize = 4;
/// Word space as a fraction of the following word's font size (historical
/// layout constant, kept so spacing stays consistent with earlier versions).
pub const WORD_SPACE_EM: f32 = 0.28;
/// Fallback families are indexed by `4 + family * 4 + role`.
const FALLBACK_BASE: u16 = 4;
const MAX_FALLBACK_FAMILIES: usize = 4;

/// A physical face: either one of the four primary style faces or a script
/// fallback face. See the module docs for the numbering scheme.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FaceId(pub u16);

impl FaceId {
    /// The regular primary reading face (role 0).
    #[allow(dead_code)] // named face id for callers selecting/routing glyph runs
    pub const BODY: FaceId = FaceId(0);

    /// Primary style role (0 body, 1 bold, 2 italic, 3 bold-italic) for this
    /// face. Fallback faces map to the role they substitute.
    #[inline]
    pub fn role(self) -> usize {
        if self.0 < PRIMARY_FACES as u16 {
            self.0 as usize
        } else {
            ((self.0 - FALLBACK_BASE) % PRIMARY_FACES as u16) as usize
        }
    }

    #[inline]
    pub fn is_primary(self) -> bool {
        self.0 < PRIMARY_FACES as u16
    }
}

/// Raw font program used by `rustybuzz` for shaping.
///
/// The `rustybuzz::Face` borrows from the owned program bytes; both live in
/// this struct, `face` is declared first (so it is dropped before `_data`), and
/// the heap buffer of an `Arc<[u8]>` never moves or changes. That makes the
/// erased lifetime sound.
pub struct FontProgram {
    /// Declared before `_data` so the borrowing face is dropped first.
    face: rustybuzz::Face<'static>,
    /// Owns the heap buffer `face` borrows from; never read after construction.
    _data: Arc<[u8]>,
    upem: f32,
    /// True when the font covers the core Arabic/Persian repertoire *and*
    /// actually performs Arabic joining (GSUB forms and lam-alef ligature).
    arabic_ok: bool,
}

// `rustybuzz::Face` is immutable after construction and only holds shared
// references into `data`; it contains no interior mutability used by shaping.
unsafe impl Send for FontProgram {}
unsafe impl Sync for FontProgram {}

impl std::fmt::Debug for FontProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontProgram")
            .field("upem", &self.upem)
            .field("arabic_ok", &self.arabic_ok)
            .finish()
    }
}

impl FontProgram {
    /// Parse raw font bytes (TTF/OTF) for shaping. Returns `None` for data that
    /// is not a usable OpenType font.
    pub fn new(data: Arc<[u8]>) -> Option<Self> {
        let bytes: &[u8] = &data;
        // SAFETY: `bytes` points into `data`'s heap allocation, which is kept
        // alive by the `data` field for as long as `self` exists and is never
        // mutated or reallocated. `face` is dropped before `data`.
        let static_bytes: &'static [u8] =
            unsafe { std::mem::transmute::<&[u8], &'static [u8]>(bytes) };
        let face = rustybuzz::Face::from_slice(static_bytes, 0)?;
        let upem = face.units_per_em() as f32;
        if !(upem.is_finite() && upem > 0.0) {
            return None;
        }
        // `Face` derefs to `ttf_parser::Face`.
        let has = |c: char| ttf_has_glyph(&face, c);
        let mut arabic_ok = false;
        if ARABIC_PROBE.chars().all(has) {
            let raw: Vec<u16> = "سلام".chars().filter_map(|c| ttf_gid(&face, c)).collect();
            let shaped = probe_shape(&face, "سلام", Direction::RightToLeft);
            let joined = !shaped.is_empty()
                && shaped.iter().all(|g| *g != 0)
                && shaped.iter().any(|g| !raw.contains(g));
            // Lam followed by alef must collapse into one ligature glyph.
            let lam_alef = probe_shape(&face, "لا", Direction::RightToLeft);
            arabic_ok = joined && lam_alef.len() == 1 && lam_alef[0] != 0;
        }
        Some(Self {
            face,
            _data: data,
            upem,
            arabic_ok,
        })
    }

    /// The shaping face backed by this program's font data.
    pub fn face(&self) -> &rustybuzz::Face<'_> {
        &self.face
    }

    /// Units per em of the program.
    pub fn upem(&self) -> f32 {
        self.upem
    }

    /// Whether the font can shape Arabic-script text with real joining forms.
    pub fn arabic_capable(&self) -> bool {
        self.arabic_ok
    }

    /// True when the font's character map has a glyph for `c`.
    pub fn covers(&self, c: char) -> bool {
        ttf_has_glyph(&self.face, c)
    }
}

/// Core Arabic/Persian probe repertoire: Arabic letters, Persian-specific
/// letters, harakat, tatweel, Arabic punctuation and both digit sets.
const ARABIC_PROBE: &str = "ءآأؤإئابةتثجحخدذرزسشصضطظعغفقكلمنهوىيپچژگکیۀةًٌٍَُِّْٰـ،؛؟۰۱۲۳۴۵۶۷۸۹٠١٢٣٤٥٦٧٨٩";

fn ttf_has_glyph(face: &rustybuzz::Face<'_>, c: char) -> bool {
    ttf_gid(face, c).is_some()
}

fn ttf_gid(face: &rustybuzz::Face<'_>, c: char) -> Option<u16> {
    // `Face` derefs to `ttf_parser::Face`.
    let tt: &rustybuzz::ttf_parser::Face<'_> = face;
    tt.glyph_index(c).map(|g| g.0)
}

fn probe_shape(face: &rustybuzz::Face<'_>, text: &str, dir: Direction) -> Vec<u16> {
    let mut buffer = UnicodeBuffer::new();
    buffer.push_str(text);
    buffer.set_direction(dir);
    let out = rustybuzz::shape(face, &[], buffer);
    out.glyph_infos()
        .iter()
        .map(|i| i.glyph_id as u16)
        .collect()
}

/// One physical face ready for drawing and shaping.
pub struct FaceEntry {
    pub arc: FontArc,
    pub program: Arc<FontProgram>,
    pub upem: f32,
}

impl std::fmt::Debug for FaceEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FaceEntry")
            .field("upem", &self.upem)
            .finish()
    }
}

fn load_face_file(path: &str) -> Option<FaceEntry> {
    let bytes = std::fs::read(path).ok()?;
    let program_data: Arc<[u8]> = Arc::from(bytes.as_slice());
    let program = Arc::new(FontProgram::new(program_data)?);
    let arc = FontArc::try_from_vec(bytes).ok()?;
    let upem = program.upem();
    Some(FaceEntry { arc, program, upem })
}

/// One system fallback family: regular, bold, and the upright face used for
/// italic roles (most Arabic system faces have no true italic).
struct FallbackFamily {
    roles: [Arc<FaceEntry>; PRIMARY_FACES],
}

/// Deterministic Arabic-capable system fallback chain.
///
/// Families are tried in this order. A family is accepted only when its
/// regular face covers [`ARABIC_PROBE`] and performs real Arabic joining. No
/// font bytes are embedded; the chain is resolved from installed system fonts
/// the first time it is needed (and stays empty on systems without one).
struct FallbackSet {
    families: Vec<FallbackFamily>,
}

static FALLBACKS: OnceLock<FallbackSet> = OnceLock::new();

fn fallback_candidates() -> &'static [(&'static [&'static str], &'static [&'static str])] {
    &[
        // High-quality Naskh / sans Arabic faces when the user has them installed.
        (
            &[
                "C:/Windows/Fonts/NotoNaskhArabic-Regular.ttf",
                "C:/Windows/Fonts/NotoNaskhArabicUI-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoNaskhArabic-Regular.ttf",
                "/usr/share/fonts/noto-areb/kacst/NotoNaskhArabic-Regular.ttf",
            ],
            &[
                "C:/Windows/Fonts/NotoNaskhArabic-Bold.ttf",
                "C:/Windows/Fonts/NotoNaskhArabicUI-Bold.ttf",
                "/usr/share/fonts/truetype/noto/NotoNaskhArabic-Bold.ttf",
            ],
        ),
        (
            &[
                "C:/Windows/Fonts/NotoSansArabic-Regular.ttf",
                "C:/Windows/Fonts/NotoSansArabicUI-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf",
            ],
            &[
                "C:/Windows/Fonts/NotoSansArabic-Bold.ttf",
                "C:/Windows/Fonts/NotoSansArabicUI-Bold.ttf",
                "/usr/share/fonts/truetype/noto/NotoSansArabic-Bold.ttf",
            ],
        ),
        // Faces shipped with Windows 10/11 (Arabic, Persian, Hebrew, Latin).
        (
            &["C:/Windows/Fonts/segoeui.ttf"],
            &["C:/Windows/Fonts/segoeuib.ttf"],
        ),
        (
            &[
                "C:/Windows/Fonts/tahoma.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            ],
            &[
                "C:/Windows/Fonts/tahomabd.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            ],
        ),
        (
            &["C:/Windows/Fonts/arial.ttf"],
            &["C:/Windows/Fonts/arialbd.ttf"],
        ),
        (
            &["C:/Windows/Fonts/Dubai-Regular.ttf"],
            &["C:/Windows/Fonts/DUBAI-BOLD.TTF"],
        ),
    ]
}

fn fallback_set() -> &'static FallbackSet {
    FALLBACKS.get_or_init(|| {
        let mut families = Vec::new();
        for (regular_paths, bold_paths) in fallback_candidates() {
            if families.len() >= MAX_FALLBACK_FAMILIES {
                break;
            }
            let Some(regular) = regular_paths.iter().find_map(|p| load_face_file(p)) else {
                continue;
            };
            let probe_ok = ARABIC_PROBE.chars().all(|c| regular.program.covers(c));
            if !probe_ok || !regular.program.arabic_capable() {
                continue;
            }
            let regular = Arc::new(regular);
            let bold = bold_paths
                .iter()
                .find_map(|p| load_face_file(p))
                .filter(|b| {
                    ARABIC_PROBE.chars().all(|c| b.program.covers(c)) && b.program.arabic_capable()
                })
                .map(Arc::new)
                .unwrap_or_else(|| regular.clone());
            families.push(FallbackFamily {
                roles: [regular.clone(), bold.clone(), regular, bold],
            });
        }
        FallbackSet { families }
    })
}

/// Resolve a fallback face id (`>= 4`) to its loaded face, or `None` for a
/// primary id or when no system fallback family is installed.
pub fn system_fallback_face(id: FaceId) -> Option<&'static FaceEntry> {
    if id.0 < FALLBACK_BASE {
        return None;
    }
    let set = fallback_set();
    let rel = (id.0 - FALLBACK_BASE) as usize;
    let family = rel / PRIMARY_FACES;
    let role = rel % PRIMARY_FACES;
    set.families.get(family).map(|f| f.roles[role].as_ref())
}

/// Number of loaded system fallback families (tests / diagnostics).
pub fn fallback_family_count() -> usize {
    fallback_set().families.len()
}

/// The shaping-side fonts of one [`EpubStyle`](crate::epub::EpubStyle): raw
/// programs for the four primary faces plus the shared system fallback chain.
#[derive(Clone, Default)]
pub struct TextFonts {
    primary: [Option<Arc<FontProgram>>; PRIMARY_FACES],
}

impl TextFonts {
    /// Build from raw program bytes for body, bold, italic, bold-italic.
    /// Unparsable or missing entries leave that primary role unshaped; the
    /// EPUB layer then measures plain left-to-right words with `ab_glyph`.
    pub fn new(programs: [Option<Arc<FontProgram>>; PRIMARY_FACES]) -> Self {
        Self { primary: programs }
    }

    /// The primary shaping program for a typographic role, if available.
    pub fn primary(&self, role: usize) -> Option<&Arc<FontProgram>> {
        self.primary.get(role).and_then(|p| p.as_ref())
    }

    /// The shaping program behind any face id.
    pub fn program(&self, id: FaceId) -> Option<&Arc<FontProgram>> {
        if id.0 < FALLBACK_BASE {
            self.primary.get(id.0 as usize).and_then(|p| p.as_ref())
        } else {
            system_fallback_face(id).map(|e| &e.program)
        }
    }

    /// Face ids to try for a run in typographic `role`, most preferred first:
    /// the selected reading face, then every installed Arabic-capable fallback
    /// family (weight-matched, italic roles use the upright fallback).
    fn candidates(&self, role: usize) -> Vec<FaceId> {
        let mut out = Vec::with_capacity(1 + MAX_FALLBACK_FAMILIES);
        out.push(FaceId(role as u16));
        for family in 0..fallback_family_count() {
            out.push(FaceId(
                FALLBACK_BASE + (family * PRIMARY_FACES) as u16 + role as u16,
            ));
        }
        out
    }

    /// Resolve the bidi levels of one logical paragraph and shape its words.
    ///
    /// `roles` and `texts` describe the words in logical reading order. Each
    /// returned [`ShapedWord`] corresponds to the word at the same index.
    /// `forced_base` overrides the paragraph direction (`Some(true)` = RTL,
    /// `Some(false)` = LTR); `None` lets UAX #9 rules P2/P3 pick it from the
    /// first strong character.
    pub fn resolve_paragraph(
        &self,
        roles: &[usize],
        texts: &[&str],
        forced_base: Option<bool>,
    ) -> Vec<ShapedWord> {
        let n = texts.len();
        if n == 0 {
            return Vec::new();
        }
        let mut para = String::new();
        // Character range of each word inside `para`.
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(n);
        for (i, text) in texts.iter().enumerate() {
            if i > 0 {
                para.push(' ');
            }
            let start = para.chars().count();
            para.push_str(text);
            ranges.push((start, start + text.chars().count()));
        }
        let default_level = match forced_base {
            Some(true) => Some(Level::rtl()),
            Some(false) => Some(Level::ltr()),
            None => None,
        };
        let info = ParagraphBidiInfo::new(&para, default_level);
        let base_rtl = info.paragraph_level.is_rtl();
        let char_levels: Vec<u8> = para
            .char_indices()
            .map(|(byte, _)| info.levels[byte].number())
            .collect();
        // Language hint for the whole paragraph: a paragraph containing
        // Persian-specific letters is shaped as Persian, so fonts with `locl`
        // rules pick Farsi yeh/kaf forms consistently for every word.
        let mut arabic_words = false;
        let mut lang_hint: Option<&'static str> = None;
        for text in texts {
            for c in text.chars() {
                if is_arabic_script_char(c) {
                    arabic_words = true;
                    if is_persian_marker(c) && lang_hint.is_none() {
                        lang_hint = Some("fa");
                    } else if is_urdu_marker(c) && lang_hint.is_none() {
                        lang_hint = Some("ur");
                    }
                }
            }
        }
        if arabic_words && lang_hint.is_none() {
            lang_hint = Some("ar");
        }
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let (start, end) = ranges[i];
            let levels = &char_levels[start..end];
            let gap_level = if i == 0 {
                levels
                    .first()
                    .copied()
                    .unwrap_or(if base_rtl { 1 } else { 0 })
            } else {
                char_levels[start - 1]
            };
            let word = self.shape_word_with_hint(
                roles.get(i).copied().unwrap_or(0),
                texts[i],
                levels,
                base_rtl,
                gap_level,
                lang_hint,
            );
            out.push(word);
        }
        out
    }

    /// Shape one word given the resolved bidi level of each of its characters
    /// (Unicode scalar order, same length as `text.chars().count()`).
    pub fn shape_word(
        &self,
        role: usize,
        text: &str,
        levels: &[u8],
        base_rtl: bool,
        gap_level: u8,
    ) -> ShapedWord {
        self.shape_word_with_hint(role, text, levels, base_rtl, gap_level, None)
    }

    fn shape_word_with_hint(
        &self,
        role: usize,
        text: &str,
        levels: &[u8],
        base_rtl: bool,
        gap_level: u8,
        lang_hint: Option<&'static str>,
    ) -> ShapedWord {
        let chars: Vec<char> = text.chars().collect();
        let n = chars.len();
        let role = role.min(PRIMARY_FACES - 1);
        let mut runs: Vec<ShapedRun> = Vec::new();
        let mut seg_start = 0usize;
        while seg_start < n {
            let lvl = levels.get(seg_start).copied().unwrap_or(0);
            let mut seg_end = seg_start + 1;
            while seg_end < n && levels.get(seg_end).copied().unwrap_or(0) == lvl {
                seg_end += 1;
            }
            for (a, b, script) in split_scripts(&chars, seg_start, seg_end) {
                self.itemize_and_shape(role, &chars, a, b, lvl, script, lang_hint, &mut runs);
            }
            seg_start = seg_end;
        }
        let glyph_count: u32 = runs.iter().map(|r| r.glyphs.len() as u32).sum();
        let advance_em: f32 = runs.iter().map(|r| r.advance_em).sum();
        ShapedWord {
            base_rtl,
            gap_level,
            runs,
            char_count: n.min(u16::MAX as usize) as u16,
            glyph_count: glyph_count.min(u16::MAX as u32) as u16,
            advance_em,
            legacy: false,
        }
    }

    /// Choose a covering face (or split on missing characters as a last
    /// resort) for the logical character range `[a, b)` and shape it.
    #[allow(clippy::too_many_arguments)]
    fn itemize_and_shape(
        &self,
        role: usize,
        chars: &[char],
        a: usize,
        b: usize,
        level: u8,
        script: Option<Script>,
        lang_hint: Option<&'static str>,
        out: &mut Vec<ShapedRun>,
    ) {
        if a >= b {
            return;
        }
        let rtl = level % 2 == 1;
        let arabic = script == Some(Script::Arabic);
        let candidates = self.candidates(role);
        let usable: Vec<(FaceId, &Arc<FontProgram>)> = candidates
            .iter()
            .filter_map(|id| {
                self.program(*id)
                    .filter(|p| !arabic || p.arabic_capable())
                    .map(|p| (*id, p))
            })
            .collect();
        let slice = &chars[a..b];
        // First choice: one face covering the entire range.
        if let Some((id, program)) = usable
            .iter()
            .find(|(_, program)| slice.iter().all(|c| !needs_glyph(*c) || program.covers(*c)))
        {
            let text: String = slice.iter().collect();
            out.push(shape_run(
                &text,
                a as u16,
                level,
                rtl,
                *id,
                program,
                language_for(script, slice, lang_hint),
            ));
            return;
        }
        // Last resort (no single font has every glyph): greedily group
        // consecutive characters covered by the same face.
        let fallback_face = usable.first().copied().or_else(|| {
            candidates
                .iter()
                .find_map(|id| self.program(*id).map(|p| (*id, p)))
        });
        let Some((default_id, default_program)) = fallback_face else {
            // No shaping program at all: keep an empty run so the word still
            // has a visual box. The EPUB layer only reaches this for styles
            // built without raw font data; plain LTR words there are measured
            // with `ab_glyph` instead.
            out.push(ShapedRun {
                char_start: a as u16,
                char_end: b as u16,
                level,
                rtl,
                face: FaceId(role as u16),
                glyphs: Vec::new(),
                advance_em: 0.0,
            });
            return;
        };
        let mut k = a;
        while k < b {
            let c = chars[k];
            let chosen = usable
                .iter()
                .find(|(_, p)| !needs_glyph(c) || p.covers(c))
                .copied()
                .unwrap_or((default_id, default_program));
            let mut e = k + 1;
            while e < b {
                let ce = chars[e];
                // Extend while the same face covers the next character; a
                // character another face covers ends the run, while one with
                // no glyph anywhere stays in the current run.
                if needs_glyph(ce)
                    && !chosen.1.covers(ce)
                    && usable.iter().any(|(_, p)| p.covers(ce))
                {
                    break;
                }
                e += 1;
            }
            let text: String = chars[k..e].iter().collect();
            out.push(shape_run(
                &text,
                k as u16,
                level,
                rtl,
                chosen.0,
                chosen.1,
                language_for(script, &chars[k..e], lang_hint),
            ));
            k = e;
        }
    }
}

// ---------------------------------------------------------------------------
// Shaping output
// ---------------------------------------------------------------------------

/// One shaped glyph. Coordinates are in em units relative to the shaped run:
/// the run's visual left edge and the baseline. All glyphs of a [`ShapedRun`]
/// are stored in visual left-to-right order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapedGlyph {
    /// Glyph id in [`ShapedRun::face`]'s font program (not a Unicode cmap id).
    pub gid: u16,
    /// Glyph origin x offset from the run's visual left edge, in em units
    /// (includes the shaping engine's `x_offset` for marks).
    pub x_em: f32,
    /// Glyph origin y offset above the baseline, in em units, positive up
    /// (includes the shaping engine's `y_offset` for marks).
    pub y_em: f32,
    /// Horizontal advance in em units.
    pub advance_em: f32,
    /// First logical character (Unicode scalar index inside the word piece)
    /// of this glyph's cluster.
    pub cluster_start: u16,
    /// One past the last logical character of this glyph's cluster. Glyphs
    /// sharing a cluster (base + mark) have the same range, and ligatures span
    /// all characters they replace.
    pub cluster_end: u16,
}

/// A run of shaped glyphs with one embedding level, direction, script and face.
/// Runs are stored in logical order (ascending `char_start`).
#[derive(Clone, Debug, PartialEq)]
pub struct ShapedRun {
    /// First logical character (Unicode scalar index inside the word piece).
    pub char_start: u16,
    /// One past the last logical character of this run.
    pub char_end: u16,
    /// Bidi embedding level (odd = right-to-left).
    pub level: u8,
    /// Visual direction of the run (`level` is odd).
    pub rtl: bool,
    /// Face used to shape (and draw) this run.
    pub face: FaceId,
    /// Shaped glyphs in visual left-to-right order with positive advances.
    pub glyphs: Vec<ShapedGlyph>,
    /// Total advance of all glyphs, without letter spacing, in em units.
    pub advance_em: f32,
}

/// One logical word after bidi resolution and OpenType shaping.
///
/// The word's text itself stays logical and untouched; `runs` partition its
/// characters into directional/script/font runs and `glyphs` are the visual
/// glyph sequence of each run. To lay a line out visually, use [`layout_line`].
#[derive(Clone, Debug, PartialEq)]
pub struct ShapedWord {
    /// Base (paragraph) direction this word was resolved in; odd = RTL.
    pub base_rtl: bool,
    /// Bidi level of the space separating this word from the previous logical
    /// word of its paragraph (used when re-wrapping paragraphs in Flow).
    pub gap_level: u8,
    /// Runs in logical order. Their union covers `0..char_count`.
    pub runs: Vec<ShapedRun>,
    /// Number of Unicode scalar values in the word piece.
    pub char_count: u16,
    /// Total number of glyphs across all runs.
    pub glyph_count: u16,
    /// Sum of all glyph advances in em units (without letter spacing).
    pub advance_em: f32,
    /// True when this word was measured with `ab_glyph` character advances
    /// because no shaping program was available for its face. Such a word is
    /// always plain left-to-right single-run text.
    pub legacy: bool,
}

impl ShapedWord {
    /// Width of the word in page units for a font size and letter spacing
    /// (letter spacing is inserted between consecutive glyphs of the word).
    pub fn width(&self, size: f32, letter_spacing: f32) -> f32 {
        let mut w = self.advance_em * size;
        if self.glyph_count > 1 {
            w += letter_spacing * (self.glyph_count - 1) as f32;
        }
        w
    }

    /// True when any run of the word is right-to-left.
    #[allow(dead_code)] // geometry helper for selection/hit-testing layered on top
    pub fn has_rtl(&self) -> bool {
        self.runs.iter().any(|r| r.rtl)
    }

    /// Resolved bidi level of every logical character of the word.
    pub fn levels(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.char_count as usize];
        for run in &self.runs {
            let a = (run.char_start as usize).min(out.len());
            let b = (run.char_end as usize).min(out.len());
            for slot in &mut out[a..b] {
                *slot = run.level;
            }
        }
        out
    }

    /// The run containing logical character `index`, if any.
    #[allow(dead_code)] // geometry helper for selection/hit-testing layered on top
    pub fn run_at_char(&self, index: u16) -> Option<&ShapedRun> {
        self.runs
            .iter()
            .find(|r| r.char_start <= index && index < r.char_end)
    }
}

fn is_arabic_script_char(c: char) -> bool {
    c.script() == Script::Arabic
}

fn is_persian_marker(c: char) -> bool {
    matches!(
        c,
        '\u{067E}' | '\u{0686}' | '\u{0698}' | '\u{06AF}' | '\u{06A9}' | '\u{06CC}' | '\u{06C0}'
    )
}

fn is_urdu_marker(c: char) -> bool {
    matches!(
        c,
        '\u{0679}'
            | '\u{0688}'
            | '\u{0691}'
            | '\u{06BA}'
            | '\u{06BE}'
            | '\u{06C1}'
            | '\u{06C2}'
            | '\u{06C3}'
            | '\u{06D2}'
            | '\u{06D3}'
    )
}

/// Language tag for a shaped run: Arabic script runs get `fa`/`ur` when the
/// text uses Persian/Urdu-specific letters (or the paragraph hint says so),
/// otherwise `ar`; other scripts leave the language unset.
fn language_for(
    script: Option<Script>,
    chars: &[char],
    hint: Option<&'static str>,
) -> Option<&'static str> {
    if script != Some(Script::Arabic) {
        return None;
    }
    if chars.iter().any(|c| is_persian_marker(*c)) {
        return Some("fa");
    }
    if chars.iter().any(|c| is_urdu_marker(*c)) {
        return Some("ur");
    }
    Some(hint.unwrap_or("ar"))
}

fn strong_script(c: char) -> Option<Script> {
    match c.script() {
        Script::Common | Script::Inherited | Script::Unknown => None,
        other => Some(other),
    }
}

/// Split `[a, b)` into sub-ranges of a single strong script. Characters with
/// Common/Inherited script (digits, punctuation, harakat) attach to the
/// preceding strong script, or to the following one when leading.
fn split_scripts(chars: &[char], a: usize, b: usize) -> Vec<(usize, usize, Option<Script>)> {
    let mut out = Vec::new();
    let mut rs = a;
    let mut script: Option<Script> = None;
    for i in a..b {
        let Some(s) = strong_script(chars[i]) else {
            continue;
        };
        match script {
            None => script = Some(s),
            Some(cur) if cur != s => {
                let mut cut = i;
                while cut > rs && strong_script(chars[cut - 1]).is_none() {
                    cut -= 1;
                }
                if cut > rs {
                    out.push((rs, cut, Some(cur)));
                    rs = cut;
                }
                script = Some(s);
            }
            _ => {}
        }
    }
    if rs < b {
        out.push((rs, b, script));
    }
    out
}

/// Characters that must not force a font to have a visible glyph: joiners,
/// directional controls and other default-ignorable formatting characters.
fn needs_glyph(c: char) -> bool {
    if c.is_whitespace() || c.is_control() {
        return false;
    }
    !matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// Shape `text` with one font program in one direction.
#[allow(clippy::too_many_arguments)]
fn shape_run(
    text: &str,
    char_start: u16,
    level: u8,
    rtl: bool,
    face: FaceId,
    program: &FontProgram,
    lang: Option<&'static str>,
) -> ShapedRun {
    let upem = program.upem;
    let mut buffer = UnicodeBuffer::new();
    buffer.push_str(text);
    buffer.set_direction(if rtl {
        Direction::RightToLeft
    } else {
        Direction::LeftToRight
    });
    if let Some(tag) = lang {
        if let Ok(language) = tag.parse::<Language>() {
            buffer.set_language(language);
        }
    }
    let output = rustybuzz::shape(program.face(), &[], buffer);
    let char_count = text.chars().count() as u16;
    let mut char_bytes: Vec<u32> = text.char_indices().map(|(i, _)| i as u32).collect();
    char_bytes.push(text.len() as u32);
    let mut glyphs: Vec<ShapedGlyph> = Vec::with_capacity(output.glyph_infos().len());
    let mut pen = 0.0f32;
    for (info, pos) in output
        .glyph_infos()
        .iter()
        .zip(output.glyph_positions().iter())
    {
        let advance = pos.x_advance as f32 / upem;
        let x_offset = pos.x_offset as f32 / upem;
        let y_offset = pos.y_offset as f32 / upem;
        // `cluster` is a UTF-8 byte offset into `text`.
        let cidx = match char_bytes.binary_search(&info.cluster) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let cidx = cidx.min(char_count as usize) as u16;
        // Cluster indices are reported relative to the whole word piece
        // (run-local index + this run's starting character), so every glyph
        // of a multi-run word maps directly into logical source offsets.
        glyphs.push(ShapedGlyph {
            gid: info.glyph_id as u16,
            x_em: pen + x_offset,
            y_em: y_offset,
            advance_em: advance,
            cluster_start: char_start.saturating_add(cidx),
            cluster_end: char_start.saturating_add(cidx),
        });
        pen += advance;
    }
    // Cluster extents in logical order: each glyph's cluster spans up to the
    // next larger cluster start in the run (or the run end).
    let mut starts: Vec<u16> = glyphs
        .iter()
        .map(|g| g.cluster_start.saturating_sub(char_start))
        .collect();
    starts.sort_unstable();
    starts.dedup();
    for glyph in &mut glyphs {
        let relative = glyph.cluster_start.saturating_sub(char_start);
        let end = match starts.binary_search(&relative) {
            Ok(i) => starts.get(i + 1).copied().unwrap_or(char_count),
            Err(_) => relative,
        };
        glyph.cluster_end = char_start.saturating_add(end.max(relative));
    }
    ShapedRun {
        char_start,
        char_end: char_start.saturating_add(char_count),
        level,
        rtl,
        face,
        glyphs,
        advance_em: pen,
    }
}

// ---------------------------------------------------------------------------
// Shared line placement (fixed pages and Flow columns)
// ---------------------------------------------------------------------------

/// Read-only view of one logical word on a line, implemented by the fixed-page
/// `Word` and the Flow `FlowWord` so both use the same placement engine.
pub trait LineWord {
    /// The shaped (or legacy-measured) word.
    fn shaped(&self) -> &ShapedWord;
    /// Font size of this word in page/column units.
    fn word_size(&self) -> f32;
    /// True when this word continues the previous logical word (a character-
    /// split fragment): the gap before it is letter spacing, not a word space.
    fn is_cont(&self) -> bool;
}

/// One shaped run placed on a line, in visual left-to-right order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedRun {
    /// Index of the logical word in the line's word list.
    pub word: u16,
    /// Index of the run in that word's [`ShapedWord::runs`].
    pub run: u16,
    /// Left edge of the run's advance box in page/column units.
    pub x: f32,
    /// Advance width of the run's box: its shaped advance plus letter spacing
    /// after every glyph except the word's last visual glyph, which carries none.
    pub width: f32,
    /// Direction of the run (odd bidi level).
    pub rtl: bool,
    /// Resolved bidi embedding level of the run.
    pub level: u8,
    /// Face the run was shaped with.
    pub face: FaceId,
    /// Number of glyphs in the run.
    pub glyph_count: u16,
}

impl PlacedRun {
    /// Right edge of the run's advance box.
    #[allow(dead_code)] // geometry helper for selection/hit-testing layered on top
    pub fn right(&self) -> f32 {
        self.x + self.width
    }
}

/// Result of placing one logical line visually.
///
/// `runs` is in visual left-to-right order and covers all glyph-bearing runs;
/// `word_boxes[logical_word]` is the visual `(x0, x1)` extent of that word, so
/// search highlights and anchors can box logical words regardless of order.
#[derive(Clone, Debug, Default)]
pub struct VisualLayout {
    /// Positioned runs in visual left-to-right order.
    pub runs: Vec<PlacedRun>,
    /// Total advance width of the line content.
    #[allow(dead_code)] // layout metadata consumed by selection/hit-testing layered on top
    pub width: f32,
    /// Left edge of the visual line content (`left` for LTR base, `right -
    /// width` for RTL base).
    #[allow(dead_code)] // layout metadata consumed by selection/hit-testing layered on top
    pub origin_x: f32,
    /// Paragraph base direction of this line (odd base level).
    #[allow(dead_code)] // layout metadata consumed by selection/hit-testing layered on top
    pub base_rtl: bool,
    /// Visual `(x0, x1)` box of each logical word, indexed like the line's words.
    pub word_boxes: Vec<(f32, f32)>,
}

impl VisualLayout {
    /// Visual box of a logical word on this line.
    pub fn word_box(&self, word: usize) -> Option<(f32, f32)> {
        self.word_boxes.get(word).copied()
    }

    /// Runs of a logical word in visual left-to-right order.
    #[allow(dead_code)] // geometry helper for selection/hit-testing layered on top
    pub fn runs_of_word(&self, word: u16) -> impl Iterator<Item = &PlacedRun> {
        self.runs.iter().filter(move |r| r.word == word)
    }

    /// Leftmost and rightmost ink-advance extents of the whole line.
    pub fn bounds_x(&self) -> Option<(f32, f32)> {
        let mut it = self.word_boxes.iter().copied();
        let first = it.next()?;
        Some(it.fold(first, |acc, b| (acc.0.min(b.0), acc.1.max(b.1))))
    }
}

/// Lay out one already-wrapped logical line visually.
///
/// * `words` — logical word pieces with shaped data.
/// * `left` / `right` — horizontal content bounds of the page or Flow column.
/// * `letter_spacing` — extra page units after each non-final glyph of a word.
/// * `stretch` — extra page units added to every inter-word gap (fixed-page
///   justification); Flow passes `0.0`.
///
/// Base direction comes from the words' paragraph (`ShapedWord::base_rtl`).
/// The shaped runs and space gaps are reordered with UAX #9 rule L2 through
/// `unicode_bidi`. RTL-base lines are right-aligned to `right`; LTR-base lines
/// are left-aligned to `left`.
pub fn layout_line<W: LineWord>(
    words: &[W],
    left: f32,
    right: f32,
    letter_spacing: f32,
    stretch: f32,
) -> VisualLayout {
    let n = words.len();
    if n == 0 {
        return VisualLayout {
            origin_x: left,
            ..Default::default()
        };
    }
    let base_rtl = words[0].shaped().base_rtl;
    enum Atom {
        Run { word: u16, run: u16 },
        Gap,
    }
    // (atom, bidi level, gap width in page units)
    let mut atoms: Vec<(Atom, u8, f32)> = Vec::new();
    for (wi, word) in words.iter().enumerate() {
        let shaped = word.shaped();
        let size = word.word_size().max(0.0);
        if wi > 0 {
            let gap = if word.is_cont() {
                letter_spacing + stretch
            } else {
                size * WORD_SPACE_EM + letter_spacing + stretch
            };
            let prev_level = words[wi - 1]
                .shaped()
                .runs
                .last()
                .map(|r| r.level)
                .unwrap_or(0);
            let next_level = shaped.runs.first().map(|r| r.level).unwrap_or(0);
            // Character-split pieces have no space character; the zero-width
            // letter-spacing glue takes the higher neighbouring level so L2
            // never separates it from either neighbour.
            let gap_level = if word.is_cont() {
                prev_level.max(next_level)
            } else {
                shaped.gap_level
            };
            atoms.push((Atom::Gap, gap_level, gap));
        }
        for (ri, run) in shaped.runs.iter().enumerate() {
            atoms.push((
                Atom::Run {
                    word: wi as u16,
                    run: ri as u16,
                },
                run.level,
                0.0,
            ));
        }
    }
    if atoms.is_empty() {
        return VisualLayout {
            origin_x: left,
            base_rtl,
            word_boxes: vec![(left, left); n],
            ..Default::default()
        };
    }
    let levels: Vec<Level> = atoms
        .iter()
        .map(|(_, level, _)| Level::from(*level))
        .collect();
    // UAX #9 L2: visual index -> logical index.
    let order = ParagraphBidiInfo::reorder_visual(&levels);
    // Rightmost (last visual) run of every word: only that run omits the
    // trailing letter spacing after its last glyph.
    let mut last_visual_run: Vec<Option<u16>> = vec![None; n];
    for &li in &order {
        if let Atom::Run { word, run } = atoms[li].0 {
            last_visual_run[word as usize] = Some(run);
        }
    }
    let mut widths: Vec<f32> = vec![0.0; atoms.len()];
    let mut total = 0.0f32;
    for (ai, (atom, _, gap)) in atoms.iter().enumerate() {
        let w = match *atom {
            Atom::Gap => *gap,
            Atom::Run { word, run } => {
                let size = words[word as usize].word_size().max(0.0);
                let r = &words[word as usize].shaped().runs[run as usize];
                let count = r.glyphs.len() as f32;
                if count <= 0.0 {
                    0.0
                } else {
                    let trailing = count
                        - if last_visual_run[word as usize] == Some(run) {
                            1.0
                        } else {
                            0.0
                        };
                    r.advance_em * size + letter_spacing * trailing
                }
            }
        };
        widths[ai] = w;
        total += w;
    }
    let origin = if base_rtl { right - total } else { left };
    let mut pen = origin;
    let mut runs = Vec::with_capacity(atoms.len());
    let mut boxes: Vec<(f32, f32)> = vec![(f32::INFINITY, f32::NEG_INFINITY); n];
    for &li in &order {
        match atoms[li].0 {
            Atom::Gap => {}
            Atom::Run { word, run } => {
                let r = &words[word as usize].shaped().runs[run as usize];
                let width = widths[li];
                runs.push(PlacedRun {
                    word,
                    run,
                    x: pen,
                    width,
                    rtl: r.rtl,
                    level: r.level,
                    face: r.face,
                    glyph_count: r.glyphs.len() as u16,
                });
                let b = &mut boxes[word as usize];
                b.0 = b.0.min(pen);
                b.1 = b.1.max(pen + width);
            }
        }
        pen += widths[li];
    }
    for b in &mut boxes {
        if !b.0.is_finite() || !b.1.is_finite() {
            *b = (origin, origin);
        }
    }
    VisualLayout {
        runs,
        width: total,
        origin_x: origin,
        base_rtl,
        word_boxes: boxes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_system_program(names: &[&str]) -> Option<Arc<FontProgram>> {
        let dirs = [
            "C:/Windows/Fonts",
            "/usr/share/fonts/truetype/msttcorefonts",
            "/Library/Fonts",
        ];
        for name in names {
            for dir in dirs {
                let path = format!("{dir}/{name}");
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                let data: Arc<[u8]> = Arc::from(bytes.as_slice());
                if let Some(program) = FontProgram::new(data) {
                    return Some(Arc::new(program));
                }
            }
        }
        None
    }

    /// Times New Roman (the default serif) as primary faces; `None` without it.
    fn times_fonts() -> Option<TextFonts> {
        let body = load_system_program(&["times.ttf"])?;
        let bold = load_system_program(&["timesbd.ttf"]).unwrap_or_else(|| body.clone());
        let italic = load_system_program(&["timesi.ttf"]).unwrap_or_else(|| body.clone());
        let bold_italic = load_system_program(&["timesbi.ttf"]).unwrap_or_else(|| bold.clone());
        Some(TextFonts::new([
            Some(body),
            Some(bold),
            Some(italic),
            Some(bold_italic),
        ]))
    }

    /// A system font with Latin glyphs but no Arabic shaping, emulating a
    /// Latin-only reading font (Lora, Inter, a custom Latin font, ...).
    fn latin_only_program() -> Option<Arc<FontProgram>> {
        for name in [
            "consola.ttf",
            "georgia.ttf",
            "cour.ttf",
            "calibri.ttf",
            "segoepr.ttf",
        ] {
            let Some(program) = load_system_program(&[name]) else {
                continue;
            };
            if program.covers('A')
                && program.covers('1')
                && !program.arabic_capable()
                && !program.covers('س')
            {
                return Some(program);
            }
        }
        None
    }

    fn cmap_gid(program: &FontProgram, c: char) -> Option<u16> {
        ttf_gid(program.face(), c)
    }

    /// Owned line-word wrapper for `layout_line` in tests.
    struct TestWord {
        shaped: ShapedWord,
        size: f32,
        cont: bool,
    }

    impl LineWord for TestWord {
        fn shaped(&self) -> &ShapedWord {
            &self.shaped
        }
        fn word_size(&self) -> f32 {
            self.size
        }
        fn is_cont(&self) -> bool {
            self.cont
        }
    }

    fn test_words(shaped: Vec<ShapedWord>, size: f32) -> Vec<TestWord> {
        shaped
            .into_iter()
            .map(|w| TestWord {
                shaped: w,
                size,
                cont: false,
            })
            .collect()
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() <= 1e-3 * (1.0 + a.abs().max(b.abs()))
    }

    #[test]
    fn persian_paragraph_is_rtl_right_aligned_and_ordered_visually() {
        let Some(fonts) = times_fonts() else {
            return;
        };
        let texts = ["سلام", "دنیا", "چطور", "هستید؟"];
        let shaped = fonts.resolve_paragraph(&[0, 0, 0, 0], &texts, None);
        assert_eq!(shaped.len(), 4);
        for word in &shaped {
            assert!(word.base_rtl, "Persian paragraph has an RTL base direction");
            assert!(word.has_rtl());
            assert_eq!(
                word.runs.len(),
                1,
                "a pure Persian word is one directional run"
            );
            let run = &word.runs[0];
            assert!(run.rtl && run.level % 2 == 1);
            assert!(!run.glyphs.is_empty());
            assert!(
                run.glyphs.iter().all(|g| g.gid != 0),
                "Times New Roman has every Persian glyph"
            );
            // Visual glyph order is right-to-left logical order reversed:
            // the leftmost glyph belongs to the last logical character.
            assert_eq!(
                run.glyphs.first().unwrap().cluster_start,
                word.char_count - 1
            );
            assert_eq!(run.glyphs.last().unwrap().cluster_end, 1);
            // Advances are positive and glyph x positions increase left-to-right.
            let mut prev = f32::NEG_INFINITY;
            for g in &run.glyphs {
                assert!(g.advance_em > 0.0 && g.x_em > prev);
                prev = g.x_em;
            }
            assert!(close(run.advance_em, word.advance_em));
        }
        let (left, right, size) = (90.0f32, 910.0f32, 30.0f32);
        let words = test_words(shaped, size);
        let layout = layout_line(&words, left, right, 0.0, 0.0);
        assert!(layout.base_rtl);
        // Visual left-to-right order is the reverse of the logical word order.
        let visual_words: Vec<u16> = layout.runs.iter().map(|r| r.word).collect();
        assert_eq!(visual_words, vec![3, 2, 1, 0]);
        for pair in layout.runs.windows(2) {
            assert!(pair[0].x < pair[1].x, "placed runs increase left-to-right");
        }
        // The first logical word sits at the right margin; the last logical
        // word starts at the left edge of the right-aligned line.
        let b0 = layout.word_box(0).unwrap();
        let b1 = layout.word_box(1).unwrap();
        let b2 = layout.word_box(2).unwrap();
        let b3 = layout.word_box(3).unwrap();
        assert!(
            close(b0.1, right),
            "first logical word ends at the right margin: {b0:?}"
        );
        assert!(
            b0.0 > b1.0 && b1.0 > b2.0 && b2.0 > b3.0,
            "logical words march right-to-left"
        );
        assert!(close(b3.0, layout.origin_x) && close(layout.origin_x, right - layout.width));
        assert!(
            layout.width < right - left,
            "short line is right-aligned, not stretched"
        );
        let expected: f32 = words.iter().map(|w| w.shaped.width(size, 0.0)).sum::<f32>()
            + 3.0 * size * WORD_SPACE_EM;
        assert!(
            close(layout.width, expected),
            "{} vs {expected}",
            layout.width
        );
    }

    #[test]
    fn arabic_shaping_joins_forms_lam_alef_marks_tatweel_and_zwnj() {
        let Some(fonts) = times_fonts() else {
            return;
        };
        let primary = fonts.primary(0).unwrap().clone();

        // سلام: seen-initial + lam-alef ligature + meem-isolated => 3 glyphs.
        let salam = fonts.shape_word(0, "سلام", &[1, 1, 1, 1], true, 1);
        assert!(!salam.legacy);
        assert_eq!(salam.runs.len(), 1);
        let run = &salam.runs[0];
        assert_eq!(run.face, FaceId::BODY);
        assert_eq!(
            run.glyphs.len(),
            3,
            "four letters shape into three glyphs thanks to the lam-alef ligature"
        );
        assert_eq!(salam.glyph_count, 3);
        assert_eq!(salam.char_count, 4);
        // Visual order (left-to-right) is meem (logical 3), lam-alef (1..3), seen (0..1).
        assert_eq!(
            (run.glyphs[0].cluster_start, run.glyphs[0].cluster_end),
            (3, 4)
        );
        assert_eq!(
            (run.glyphs[1].cluster_start, run.glyphs[1].cluster_end),
            (1, 3)
        );
        assert_eq!(
            (run.glyphs[2].cluster_start, run.glyphs[2].cluster_end),
            (0, 1)
        );
        // Seen is drawn with its joined initial form, not the isolated cmap
        // glyph; the final meem (after the non-joining alef) stays isolated.
        let raw_seen = cmap_gid(&primary, 'س').unwrap();
        assert_ne!(
            run.glyphs[2].gid, raw_seen,
            "seen must be a joined initial form"
        );
        assert_eq!(
            run.glyphs[0].gid,
            cmap_gid(&primary, 'م').unwrap(),
            "meem after alef remains isolated"
        );
        for c in ['\u{0644}', '\u{0627}'] {
            assert!(
                ![run.glyphs[1].gid].contains(&cmap_gid(&primary, c).unwrap()),
                "lam-alef is a ligature glyph"
            );
        }
        // Explicit lam-alef: one glyph covering both characters.
        let la = fonts.shape_word(0, "لا", &[1, 1], true, 1);
        assert_eq!(la.runs[0].glyphs.len(), 1);
        assert_eq!(
            (
                la.runs[0].glyphs[0].cluster_start,
                la.runs[0].glyphs[0].cluster_end
            ),
            (0, 2)
        );
        let raw_la: Vec<u16> = "لا".chars().filter_map(|c| cmap_gid(&primary, c)).collect();
        assert!(
            !raw_la.contains(&la.runs[0].glyphs[0].gid),
            "lam-alef is a real ligature glyph"
        );
        // The whole-word advance equals the shaped advance (width tracks ligatures).
        assert!(close(salam.width(30.0, 0.0), salam.advance_em * 30.0));
        assert_eq!(primary.arabic_capable(), true);
        #[cfg(windows)]
        {
            // HarfBuzz reference for Windows Times New Roman (upem 2048):
            // visual glyph sequence [993, 1020, 947], clusters [6, 2, 0] bytes.
            if primary.upem() == 2048.0 && primary.covers('پ') {
                assert_eq!(
                    run.glyphs.iter().map(|g| g.gid).collect::<Vec<_>>(),
                    vec![993, 1020, 947]
                );
            }
        }

        // Harakat: zero-advance mark glyphs positioned with GPOS offsets.
        let harakat = "مُحَمَّد";
        let n = harakat.chars().count() as u16;
        let marked = fonts.shape_word(0, harakat, &vec![1u8; n as usize], true, 1);
        let run = &marked.runs[0];
        assert!(
            run.glyphs.len() >= 7,
            "four base letters plus their marks: {:?}",
            run.glyphs
        );
        assert!(run
            .glyphs
            .iter()
            .all(|g| g.gid != 0 && g.cluster_end > g.cluster_start));
        let marks: Vec<&ShapedGlyph> = run.glyphs.iter().filter(|g| g.advance_em == 0.0).collect();
        assert!(!marks.is_empty(), "harakat have zero advance");
        assert!(
            marks.iter().any(|g| g.y_em.abs() > 1e-4
                || (g.x_em
                    - run
                        .glyphs
                        .iter()
                        .find(|b| b.cluster_start == g.cluster_start && b.advance_em > 0.0)
                        .map(|b| b.x_em)
                        .unwrap_or(0.0))
                .abs()
                    > 1e-4),
            "mark glyphs are positioned relative to their base: {marks:?}"
        );
        // Cluster spans cover every logical character of the word.
        let mut covered = vec![false; n as usize];
        for g in &run.glyphs {
            for c in g.cluster_start..g.cluster_end {
                covered[c as usize] = true;
            }
        }
        assert!(
            covered.iter().all(|c| *c),
            "every logical character belongs to a glyph cluster"
        );

        // Tatweel (kashida) elongates the joined word instead of breaking it.
        let extended = fonts.shape_word(0, "ســـلام", &[1, 1, 1, 1, 1, 1, 1], true, 1);
        assert!(
            extended.advance_em > salam.advance_em * 1.2,
            "tatweel widens the word"
        );
        assert!(extended.runs[0].glyphs.iter().all(|g| g.gid != 0));
        assert!(extended.runs[0].glyphs.len() >= 3);

        // ZWNJ (U+200C) blocks the join between می and روم: forms differ from
        // the fully joined spelling, and the joiner itself draws no advance.
        let with_zwnj = "می\u{200C}روم";
        let zwnj = fonts.shape_word(0, with_zwnj, &vec![1u8; with_zwnj.chars().count()], true, 1);
        let joined = fonts.shape_word(0, "میروم", &[1; 5], true, 1);
        let zr = &zwnj.runs[0];
        assert!(zr.glyphs.iter().all(|g| g.gid != 0));
        assert_ne!(
            zr.glyphs, joined.runs[0].glyphs,
            "ZWNJ changes contextual forms"
        );
        for g in &zr.glyphs {
            if g.cluster_start == 2 || g.cluster_end == 3 && g.cluster_start <= 2 {
                // Glyphs attached to the ZWNJ cluster (if any) are zero-width.
                assert_eq!(g.advance_em, 0.0);
            }
            assert!(g.cluster_end <= zwnj.char_count);
        }
    }

    #[test]
    fn persian_letters_digits_and_bidi_runs() {
        let Some(fonts) = times_fonts() else {
            return;
        };
        // All Persian-specific letters plus both digit sets, in RTL context.
        let text = "پ چ ژ گ ک ی ۰۱۲۳۴۵۶۷۸۹ ٠١٢٣٤٥٦٧٨٩";
        let texts: Vec<&str> = text.split_whitespace().collect();
        let shaped = fonts.resolve_paragraph(&vec![0; texts.len()], &texts, Some(true));
        for (word, &src) in shaped.iter().zip(texts.iter()) {
            assert!(word.base_rtl);
            for run in &word.runs {
                assert!(
                    run.glyphs.iter().all(|g| g.gid != 0),
                    "missing glyph in {src:?}"
                );
                // Every character of a shaped word maps into [0, char_count).
                for g in &run.glyphs {
                    assert!(g.cluster_end <= word.char_count && g.cluster_start < g.cluster_end);
                }
            }
        }
        // Persian letters are distinct glyphs from their Arabic look-alikes.
        let peh = fonts.shape_word(0, "پ", &[1], true, 1);
        let beh = fonts.shape_word(0, "ب", &[1], true, 1);
        assert_ne!(peh.runs[0].glyphs[0].gid, beh.runs[0].glyphs[0].gid);
        let gaf = fonts.shape_word(0, "گ", &[1], true, 1);
        let kaf = fonts.shape_word(0, "ك", &[1], true, 1);
        assert_ne!(gaf.runs[0].glyphs[0].gid, kaf.runs[0].glyphs[0].gid);

        // "عدد ۱۲۳ است": base RTL, the number is an even-level (LTR) run and
        // stays left-to-right between the two RTL words.
        let words = ["عدد", "۱۲۳", "است"];
        let shaped = fonts.resolve_paragraph(&[0, 0, 0], &words, None);
        assert!(shaped.iter().all(|w| w.base_rtl));
        let number = &shaped[1];
        assert_eq!(number.runs.len(), 1);
        assert!(
            !number.runs[0].rtl && number.runs[0].level % 2 == 0,
            "digits are an LTR run inside RTL text: {:?}",
            number.runs[0]
        );
        let clusters: Vec<u16> = number.runs[0]
            .glyphs
            .iter()
            .map(|g| g.cluster_start)
            .collect();
        assert_eq!(
            clusters,
            vec![0, 1, 2],
            "Persian digits keep left-to-right order"
        );
        assert!(
            number.runs[0].glyphs.iter().all(|g| g.gid != 0),
            "fallback covers Persian digits"
        );
        let (left, right, size) = (0.0f32, 560.0f32, 30.0f32);
        let tw = test_words(shaped, size);
        let layout = layout_line(&tw, left, right, 0.0, 0.0);
        let order: Vec<u16> = layout.runs.iter().map(|r| r.word).collect();
        assert_eq!(
            order,
            vec![2, 1, 0],
            "RTL words surround the LTR number in visual order"
        );
        let b_num = layout.word_box(1).unwrap();
        let b_ast = layout.word_box(2).unwrap();
        let b_adad = layout.word_box(0).unwrap();
        assert!(
            b_ast.1 <= b_num.0 + 1e-3 && b_num.1 <= b_adad.0 + 1e-3,
            "visual boxes: است | ۱۲۳ | عدد: {b_ast:?} {b_num:?} {b_adad:?}"
        );
        assert!(close(b_adad.1, right));
        // The digits themselves are drawn left-to-right inside their box.
        let number_run = &tw[1].shaped.runs[0];
        let placed = layout.runs.iter().find(|r| r.word == 1).unwrap();
        assert_eq!(placed.face, number_run.face);
        assert!(!placed.rtl);
    }

    #[test]
    fn mixed_direction_layout_handles_latin_arabic_and_digits_in_both_bases() {
        let Some(fonts) = times_fonts() else {
            return;
        };
        let texts = ["Hello", "مرحبا", "123"];
        let (left, right, size) = (0.0f32, 600.0f32, 30.0f32);

        // Automatic base direction: first strong character is Latin -> LTR.
        // UBA rules W2/N1/I1 give the trailing digits embedding level 2 and
        // keep the space before them in the RTL run, so L2 places "123" to the
        // left of "مرحبا" while "Hello" stays leftmost: "Hello 123 مرحبا".
        let shaped = fonts.resolve_paragraph(&[0, 0, 0], &texts, None);
        assert!(!shaped[0].base_rtl);
        assert_eq!(shaped[0].runs[0].rtl, false);
        assert_eq!(shaped[0].runs[0].level % 2, 0);
        assert_eq!(shaped[1].runs[0].rtl, true);
        assert_eq!(shaped[1].runs[0].level % 2, 1);
        assert_eq!(
            shaped[2].runs[0].rtl, false,
            "123 is an even-level (LTR) run"
        );
        assert_eq!(shaped[2].runs[0].level % 2, 0);
        let tw = test_words(shaped, size);
        let layout = layout_line(&tw, left, right, 0.0, 0.0);
        assert!(!layout.base_rtl);
        assert_eq!(
            layout.runs.iter().map(|r| r.word).collect::<Vec<_>>(),
            vec![0, 2, 1]
        );
        let b0 = layout.word_box(0).unwrap();
        let b1 = layout.word_box(1).unwrap();
        let b2 = layout.word_box(2).unwrap();
        assert!(close(b0.0, left), "LTR-base paragraph is left aligned");
        assert!(
            b0.1 <= b2.0 + 1e-3 && b2.1 <= b1.0 + 1e-3,
            "visual order Hello | 123 | مرحبا: {b0:?} {b2:?} {b1:?}"
        );
        let hello: String = tw[0].shaped.runs[0]
            .glyphs
            .iter()
            .map(|g| g.cluster_start)
            .collect::<Vec<_>>()
            .iter()
            .map(|i| texts[0].chars().nth(*i as usize).unwrap())
            .collect();
        assert_eq!(hello, "Hello", "Latin word stays left-to-right");
        let digits: String = tw[2].shaped.runs[0]
            .glyphs
            .iter()
            .map(|g| g.cluster_start)
            .collect::<Vec<_>>()
            .iter()
            .map(|i| texts[2].chars().nth(*i as usize).unwrap())
            .collect();
        assert_eq!(digits, "123");
        let ar_digits: Vec<u16> = tw[2].shaped.runs[0]
            .glyphs
            .iter()
            .map(|g| g.cluster_start)
            .collect();
        assert_eq!(ar_digits, vec![0, 1, 2]);

        // Forced RTL base ("dir=rtl"): "Hello" stays left-to-right but moves to
        // the rightmost slot, "123" becomes the leftmost word.
        let shaped = fonts.resolve_paragraph(&[0, 0, 0], &texts, Some(true));
        assert!(shaped[0].base_rtl);
        assert_eq!(
            shaped[0].runs[0].rtl, false,
            "Latin word inside RTL paragraph is still shaped LTR"
        );
        assert_eq!(shaped[0].runs[0].level % 2, 0);
        let tw = test_words(shaped, size);
        let layout = layout_line(&tw, left, right, 0.0, 0.0);
        assert!(layout.base_rtl);
        assert_eq!(
            layout.runs.iter().map(|r| r.word).collect::<Vec<_>>(),
            vec![2, 1, 0],
            "123 | مرحبا | Hello"
        );
        let b_hello = layout.word_box(0).unwrap();
        let b_ar = layout.word_box(1).unwrap();
        let b_num = layout.word_box(2).unwrap();
        assert!(b_num.1 <= b_ar.0 + 1e-3 && b_ar.1 <= b_hello.0 + 1e-3);
        assert!(close(b_hello.1, right), "RTL paragraph is right aligned");
        assert!(close(b_num.0, layout.origin_x));
        // Latin glyph order inside the rightmost word is still H-e-l-l-o.
        let hello_idx = layout.runs.iter().find(|r| r.word == 0).unwrap();
        let hello_run = &tw[0].shaped.runs[hello_idx.run as usize];
        let letters: Vec<char> = hello_run
            .glyphs
            .iter()
            .map(|g| texts[0].chars().nth(g.cluster_start as usize).unwrap())
            .collect();
        assert_eq!(letters.iter().collect::<String>(), "Hello");
        // ...while the Arabic word is visually reversed.
        let ar_placed = layout.runs.iter().find(|r| r.word == 1).unwrap();
        let ar_run = &tw[1].shaped.runs[ar_placed.run as usize];
        let first_cluster = ar_run.glyphs.first().unwrap().cluster_start;
        assert_eq!(
            first_cluster, 4,
            "leftmost Arabic glyph belongs to the final alef"
        );
        // The digits in the RTL paragraph are still drawn 1-2-3 from the left.
        let num_placed = layout.runs.iter().find(|r| r.word == 2).unwrap();
        let num_run = &tw[2].shaped.runs[num_placed.run as usize];
        assert!(!num_placed.rtl);
        assert_eq!(
            num_run
                .glyphs
                .iter()
                .map(|g| g.cluster_start)
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn parentheses_are_mirrored_and_placed_by_bidi() {
        let Some(fonts) = times_fonts() else {
            return;
        };
        let primary = fonts.primary(0).unwrap().clone();
        let (open, close) = (
            cmap_gid(&primary, '(').unwrap(),
            cmap_gid(&primary, ')').unwrap(),
        );
        assert_ne!(open, close);
        let word = "(سلام)";
        let n = word.chars().count();
        let shaped = fonts.resolve_paragraph(&[0], &[word], None);
        assert!(
            shaped[0].base_rtl,
            "parenthesised Arabic is RTL by first strong character"
        );
        let run = &shaped[0].runs[0];
        assert!(run.rtl);
        assert!(run.glyphs.iter().all(|g| g.gid != 0));
        // Logical ')' (cluster 5) is the leftmost visual glyph and is mirrored
        // to the opening-paren glyph; logical '(' (cluster 0) is rightmost and
        // drawn as the closing paren.
        let first = run.glyphs.first().unwrap();
        let last = run.glyphs.last().unwrap();
        assert_eq!(first.cluster_start, n as u16 - 1);
        assert_eq!(first.gid, open, "logical ')' uses the mirrored '(' glyph");
        assert_eq!(last.cluster_start, 0);
        assert_eq!(last.gid, close, "logical '(' uses the mirrored ')' glyph");
        assert_eq!(
            shaped[0].runs.len(),
            1,
            "parentheses and Arabic letters form one RTL run"
        );
        drop(fonts);
    }

    #[test]
    fn latin_only_reading_font_falls_back_to_an_arabic_capable_face() {
        if fallback_family_count() == 0 {
            return; // no system fallback installed on this platform
        }
        let Some(latin) = latin_only_program() else {
            return;
        };
        assert!(!latin.arabic_capable());
        let fonts = TextFonts::new([
            Some(latin.clone()),
            Some(latin.clone()),
            Some(latin.clone()),
            Some(latin),
        ]);
        let texts = ["Hello", "مرحبا", "123", "سلام", "دنیا؛", "چطور", "هستید؟"];
        let shaped = fonts.resolve_paragraph(&[0; 7], &texts, Some(true));
        // Latin words and digits use the selected face...
        for idx in [0usize, 2] {
            let face = shaped[idx].runs[0].face;
            assert_eq!(
                face,
                FaceId::BODY,
                "Latin/digits keep the selected reading face: {texts:?}"
            );
            assert!(shaped[idx].runs[0].glyphs.iter().all(|g| g.gid != 0));
        }
        // ...while Arabic/Persian words use an Arabic-capable system fallback.
        for idx in [1usize, 3, 4, 5, 6] {
            let word = &shaped[idx];
            assert!(word.has_rtl());
            for run in &word.runs {
                assert!(
                    !run.face.is_primary(),
                    "{:?} must not be shaped with a Latin-only face",
                    texts[idx]
                );
                assert!(run.face.0 >= FALLBACK_BASE);
                assert!(
                    run.glyphs.iter().all(|g| g.gid != 0),
                    "fallback face has every glyph of {:?}",
                    texts[idx]
                );
                assert!(!run.glyphs.is_empty());
            }
        }
        // The fallback face really joins: سلام + lam-alef -> 3 glyphs.
        assert_eq!(shaped[3].runs[0].glyphs.len(), 3);
        // Fallback bold role picks the bold member of the first family.
        let bold = fonts.resolve_paragraph(&[1, 1], &["سلام", "دنیا"], None);
        let regular_face = shaped[3].runs[0].face;
        let bold_face = bold[0].runs[0].face;
        assert_eq!(bold_face.role(), 1);
        assert_ne!(bold_face, regular_face);
        // And the fallback advance is actually wider than the Latin-only face's
        // missing-glyph advance would have been.
        assert!(bold[0].advance_em > 0.5);

        // A Persian paragraph with a Latin-only selected font: layout uses
        // fallback glyphs, right-aligned, with correct visual word order.
        let tw = test_words(shaped, 30.0);
        let layout = layout_line(&tw, 0.0, 560.0, 0.0, 0.0);
        assert!(layout.base_rtl);
        assert_eq!(
            layout.runs.iter().map(|r| r.word).collect::<Vec<_>>(),
            vec![6, 5, 4, 3, 2, 1, 0]
        );
        assert!(close(layout.word_box(0).unwrap().1, 560.0));
        for r in &layout.runs {
            let face = tw[r.word as usize].shaped.runs[r.run as usize].face;
            if r.word == 0 || r.word == 2 {
                assert_eq!(face, FaceId::BODY);
            } else {
                assert!(!face.is_primary());
            }
        }
    }

    #[test]
    fn system_fallback_chain_shapes_persian_without_any_primary_program() {
        if fallback_family_count() == 0 {
            return;
        }
        let fonts = TextFonts::new(Default::default());
        let texts = ["سلام", "دنیا", "چطور", "هستید؟", "می\u{200C}روم"];
        let shaped = fonts.resolve_paragraph(&[0, 0, 1, 0, 0], &texts, None);
        for (word, src) in shaped.iter().zip(texts.iter()) {
            assert!(word.base_rtl, "{src:?}");
            for run in &word.runs {
                assert!(run.face.0 >= FALLBACK_BASE);
                assert!(
                    run.glyphs.iter().all(|g| g.gid != 0),
                    "fallback glyphs for {src:?}"
                );
            }
        }
        assert_eq!(
            shaped[0].runs[0].glyphs.len(),
            3,
            "fallback performs lam-alef joining"
        );
        assert_eq!(
            shaped[1].runs[0].glyphs.len(),
            4,
            "دنیا has four letters/glyphs"
        );
        assert_eq!(
            shaped[2].runs[0].face.role(),
            1,
            "bold word uses the bold fallback face"
        );
        // Hebrew is covered by the same fallback family and ordered RTL.
        let hebrew = fonts.resolve_paragraph(&[0], &["שלום"], None);
        assert!(hebrew[0].base_rtl);
        assert_eq!(hebrew[0].runs[0].glyphs.first().unwrap().cluster_start, 3);
        assert!(hebrew[0].runs[0].glyphs.iter().all(|g| g.gid != 0));
        // No primary program at all, yet Latin still shapes with the fallback.
        let latin = fonts.resolve_paragraph(&[0], &["Hello"], None);
        assert!(!latin[0].base_rtl);
        assert_eq!(latin[0].runs[0].glyphs.len(), 5);
    }

    #[test]
    fn long_word_slices_shape_at_char_boundaries_and_visual_order_matches_source() {
        let Some(fonts) = times_fonts() else {
            return;
        };
        let text = "سلامدنیایزیبا";
        let n = text.chars().count();
        let shaped = fonts.resolve_paragraph(&[0], &[text], None);
        assert!(shaped[0].base_rtl);
        let full = &shaped[0];
        // Take the middle character range [2, 7) and shape just that slice:
        // cluster indices restart at zero and stay inside the slice.
        let slice = fonts.shape_word(
            0,
            &text.chars().skip(2).take(5).collect::<String>(),
            &vec![1u8; 5],
            true,
            1,
        );
        assert_eq!(slice.char_count, 5);
        assert!(slice.runs.iter().all(|r| r
            .glyphs
            .iter()
            .all(|g| g.cluster_end <= 5 && g.cluster_start < g.cluster_end)));
        assert!(slice.runs[0].rtl);
        // Reassembling glyph clusters from logical ranges would cover 0..n.
        let mut covered = vec![false; n];
        for run in &full.runs {
            for g in &run.glyphs {
                for c in g.cluster_start..g.cluster_end {
                    covered[c as usize] = true;
                }
            }
        }
        assert!(covered.iter().all(|c| *c));
    }

    #[test]
    fn justified_rtl_line_spans_both_margins() {
        let Some(fonts) = times_fonts() else {
            return;
        };
        let texts = ["سلام", "دنیا", "چطور", "هستید؟"];
        let shaped = fonts.resolve_paragraph(&[0; 4], &texts, None);
        let tw = test_words(shaped, 30.0);
        let (left, right) = (90.0f32, 910.0f32);
        let natural = layout_line(&tw, left, right, 0.0, 0.0).width;
        let stretch = (right - left - natural) / 3.0;
        let layout = layout_line(&tw, left, right, 0.0, stretch);
        let b_last = layout.word_box(3).unwrap();
        let b_first = layout.word_box(0).unwrap();
        assert!(
            close(layout.width, right - left),
            "justified width fills the column"
        );
        assert!(
            close(b_last.0, left),
            "leftmost logical-last word reaches the left margin: {b_last:?}"
        );
        assert!(
            close(b_first.1, right),
            "logical-first word reaches the right margin: {b_first:?}"
        );
    }

    #[test]
    fn digits_inside_an_arabic_word_form_an_ltr_island() {
        let Some(fonts) = times_fonts() else {
            return;
        };
        // One word: Arabic letters, then ASCII digits, then an Arabic letter.
        let text = "سنة2024م";
        let n = text.chars().count();
        let shaped = fonts.resolve_paragraph(&[0], &[text], None);
        let word = &shaped[0];
        assert!(word.base_rtl);
        assert_eq!(
            word.runs.len(),
            3,
            "letters/digits/letters resolve into three level runs: {:?}",
            word.runs.iter().map(|r| r.level).collect::<Vec<_>>()
        );
        assert_eq!(
            word.runs
                .iter()
                .map(|r| (r.char_start, r.char_end, r.level % 2))
                .collect::<Vec<_>>(),
            vec![(0, 3, 1), (3, 7, 0), (7, 8, 1)]
        );
        let digits = &word.runs[1];
        assert!(!digits.rtl);
        assert_eq!(
            digits
                .glyphs
                .iter()
                .map(|g| g.cluster_start)
                .collect::<Vec<_>>(),
            vec![3, 4, 5, 6],
            "2024 stays left-to-right"
        );
        assert!(word.runs[0].rtl && word.runs[2].rtl);
        // Every logical character belongs to exactly one run.
        assert_eq!(
            word.runs
                .iter()
                .map(|r| (r.char_end - r.char_start) as usize)
                .sum::<usize>(),
            n
        );
        // In the visual line the trailing letter (run 2) comes first from the
        // left, then the LTR digits, then the leading letters (run 0): the
        // digits keep their own order inside the right-to-left word.
        let tw = test_words(shaped, 30.0);
        let layout = layout_line(&tw, 0.0, 500.0, 0.0, 0.0);
        let order: Vec<u16> = layout.runs.iter().map(|r| r.run).collect();
        assert_eq!(order, vec![2, 1, 0]);
        let xs: Vec<f32> = layout.runs.iter().map(|r| r.x).collect();
        assert!(xs[0] < xs[1] && xs[1] < xs[2]);
        let placed_digits = &layout.runs[1];
        assert!(!placed_digits.rtl && placed_digits.glyph_count == 4);
        // The whole word is one visual box spanning all three runs.
        let (x0, x1) = layout.word_box(0).unwrap();
        assert!(close(x0, xs[0]) && close(x1, layout.runs[2].x + layout.runs[2].width));
    }
}
