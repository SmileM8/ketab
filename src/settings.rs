//! Persistent application settings.
//!
//! Saved as human-readable JSON under the per-user application data directory
//! (`%APPDATA%\Ketab` on Windows, `$XDG_CONFIG_HOME/ketab` elsewhere). Writes
//! are atomic (temporary file + rename) so a crash or power cut cannot leave a
//! half-written settings file. Unknown/missing fields fall back to defaults,
//! which makes upgrades and hand-edited files safe.

use crate::theme::{RenderStyle, ThemeColors, ThemePreset};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const SETTINGS_VERSION: u32 = 1;
pub const MIN_PAGES_PER_VIEW: usize = 1;
pub const MAX_PAGES_PER_VIEW: usize = 8;
/// Flow width freedom, as a percentage. `0` is the original comfortable Flow
/// layout (classic margins, readable column cap, the chosen number of parallel
/// columns). Higher values progressively widen the lines: outer margins and
/// internal gutters thin out, the readable width cap relaxes toward the full
/// page, and parallel columns merge until `100` is one edge-to-edge full-page
/// column. The default keeps the classic appearance unchanged.
pub const MIN_FLOW_WIDTH: u8 = 0;
pub const MAX_FLOW_WIDTH: u8 = 100;
pub const DEFAULT_FLOW_WIDTH: u8 = 0;
/// Extra contrast applied to neutral rendered book text. `0` is the original
/// theme palette; `100` moves ink to pure black or white for maximum clarity.
pub const MIN_TEXT_CONTRAST: u8 = 0;
pub const MAX_TEXT_CONTRAST: u8 = 100;
pub const DEFAULT_TEXT_CONTRAST: u8 = 0;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CustomFont {
    /// Stable id referenced by `FontSettings::family`.
    pub id: String,
    /// Friendly name shown in settings.
    pub name: String,
    /// File name inside `<data dir>/fonts/`. Relative so a moved/copied data
    /// folder keeps working.
    pub file: String,
}

impl Default for CustomFont {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            file: String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FontSettings {
    /// `"serif"`, `"sans"`, `"mono"`, an optional reading-family key (for example
    /// `"lora"` or `"atkinson"`), or a `CustomFont::id`.
    ///
    /// A bare key is always the built-in family of that name; only the
    /// `"custom:<id>"` form selects an imported font whose id happens to match a
    /// built-in key (legacy bare custom ids still work when they are not built-in).
    pub family: String,
    /// Body text size in EPUB page units (page width is 1000 units).
    pub size: f32,
    /// Line height as a multiple of the font size.
    pub line_spacing: f32,
    /// Extra distance between glyphs, in page units at the chosen size.
    pub letter_spacing: f32,
    /// Vertical gap between paragraphs/blocks, in page units.
    pub paragraph_spacing: f32,
    pub custom: Vec<CustomFont>,
}

impl Default for FontSettings {
    fn default() -> Self {
        Self {
            family: "serif".into(),
            size: 30.0,
            line_spacing: 1.42,
            letter_spacing: 0.0,
            paragraph_spacing: 4.0,
            custom: Vec::new(),
        }
    }
}

impl FontSettings {
    pub fn clamp(&mut self) {
        self.size = clamp_finite(self.size, 16.0, 64.0, 30.0);
        self.line_spacing = clamp_finite(self.line_spacing, 1.0, 2.6, 1.42);
        self.letter_spacing = clamp_finite(self.letter_spacing, -1.0, 4.0, 0.0);
        self.paragraph_spacing = clamp_finite(self.paragraph_spacing, 0.0, 32.0, 4.0);
        if self.family.is_empty() {
            self.family = "serif".into();
        }
        // Drop malformed custom font entries and keep ids unique.
        self.custom
            .retain(|f| !f.id.is_empty() && !f.file.is_empty());
        let mut seen = std::collections::HashSet::new();
        self.custom.retain(|f| seen.insert(f.id.clone()));
        // Built-in keys (generic and optional) always validate on their own, even
        // before the optional files are downloaded. An optional key never selects a
        // custom entry, even one with the same id; only "custom:" addresses an import.
        if self.family.starts_with("custom:") || !crate::fonts::is_builtin_key(&self.family) {
            let id = self.family.strip_prefix("custom:").unwrap_or(&self.family);
            if !self.custom.iter().any(|f| f.id == id) {
                self.family = "serif".into();
            }
        }
    }

    /// True when two settings select the same layout-affecting typography.
    #[allow(dead_code)]
    pub fn layout_eq(&self, other: &Self) -> bool {
        self.family == other.family
            && (self.size - other.size).abs() < 1e-4
            && (self.line_spacing - other.line_spacing).abs() < 1e-4
            && (self.letter_spacing - other.letter_spacing).abs() < 1e-4
            && (self.paragraph_spacing - other.paragraph_spacing).abs() < 1e-4
            && self.custom == other.custom
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PerformanceMode {
    /// Pick a sensible profile from the hardware and keep memory bounded.
    #[default]
    Auto,
    /// Old/low-RAM machines: fewer workers, smaller caches, cheaper image
    /// decoding. Everything still works, just with lower resolution ceilings.
    LowMemory,
    /// More workers and larger caches for fast desktops.
    Quality,
}

impl PerformanceMode {
    #[allow(dead_code)]
    pub const ALL: [PerformanceMode; 3] = [
        PerformanceMode::Auto,
        PerformanceMode::LowMemory,
        PerformanceMode::Quality,
    ];

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            PerformanceMode::Auto => "Automatic (recommended)",
            PerformanceMode::LowMemory => "Low memory (older PCs)",
            PerformanceMode::Quality => "Quality (fast PCs)",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    pub version: u32,
    pub theme: ThemePreset,
    /// Edited when the user picks Custom (or tweaks a preset colour).
    pub custom_theme: ThemeColors,
    /// Whole-window dimmer, 0 = off, 75 = quite dark. Painted over the page
    /// and all chrome together so no bright frame is left around the reader.
    pub dim_percent: u8,
    /// Rendered text contrast over the theme paper: 0 = original look,
    /// 100 = strongest separation between neutral ink and its background.
    pub text_contrast: u8,
    /// Mouse-wheel scroll multiplier. 1.0 was the old baseline; 1.8 is the
    /// faster default.
    pub scroll_speed: f32,
    /// Pages shown together in the multi-page grid (1..=8). 1 is the normal
    /// single-page/continuous reader.
    pub pages_per_view: usize,
    /// Parallel text columns shown in the whole-screen Flow reading mode
    /// (1..=8). Kept separate from the multi-page dial so switching modes does
    /// not unexpectedly multiply pages.
    pub flow_columns: usize,
    /// Flow line-width freedom (`0..=100`). `0` is the original comfortable
    /// Flow layout; higher values widen lines by shrinking outer margins and
    /// gutters, relaxing the readable width cap and using fewer parallel
    /// columns, reaching one edge-to-edge full-page column at `100`.
    pub flow_width: u8,
    pub font: FontSettings,
    /// The library is opt-in so the reader stays small and launches fast for
    /// people who only want to open files.
    pub library_enabled: bool,
    pub performance: PerformanceMode,
    pub show_scrubber: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            theme: ThemePreset::Day,
            custom_theme: ThemeColors::preset(ThemePreset::Night),
            dim_percent: 0,
            text_contrast: DEFAULT_TEXT_CONTRAST,
            scroll_speed: 1.8,
            pages_per_view: 1,
            flow_columns: 1,
            flow_width: DEFAULT_FLOW_WIDTH,
            font: FontSettings::default(),
            library_enabled: false,
            performance: PerformanceMode::Auto,
            show_scrubber: false,
        }
    }
}

impl AppSettings {
    pub fn sanitize(&mut self) {
        if self.version == 0 {
            self.version = SETTINGS_VERSION;
        }
        self.dim_percent = self.dim_percent.min(75);
        self.text_contrast = self
            .text_contrast
            .clamp(MIN_TEXT_CONTRAST, MAX_TEXT_CONTRAST);
        self.scroll_speed = clamp_finite(self.scroll_speed, 0.25, 5.0, 1.8);
        self.pages_per_view = self
            .pages_per_view
            .clamp(MIN_PAGES_PER_VIEW, MAX_PAGES_PER_VIEW);
        self.flow_columns = self
            .flow_columns
            .clamp(MIN_PAGES_PER_VIEW, MAX_PAGES_PER_VIEW);
        self.flow_width = self.flow_width.clamp(MIN_FLOW_WIDTH, MAX_FLOW_WIDTH);
        self.font.clamp();
    }

    /// Resolved colours for the selected preset (or custom palette).
    pub fn colors(&self) -> ThemeColors {
        ThemeColors::resolve(self.theme, &self.custom_theme)
    }

    /// Palette passed to page rasterization.
    pub fn render_style(&self) -> RenderStyle {
        self.colors().render_style_with_contrast(self.text_contrast)
    }

    /// Whole-window dimmer opacity in 0..=1.
    pub fn dim_alpha(&self) -> f32 {
        self.dim_percent.min(75) as f32 / 100.0
    }

    pub fn load() -> Self {
        Self::load_from(&settings_path())
    }

    /// Load tolerantly: a missing or corrupt file yields defaults, never a
    /// startup failure. Values are clamped to safe ranges.
    pub fn load_from(path: &Path) -> Self {
        let value: serde_json::Value = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        // Migrate the 1.4 Flow padding preference: 100% padding was the
        // classic layout (now 0% width freedom) and 0% padding was maximum
        // freedom (now 100%). An explicit flow_width always wins.
        let mut value = value;
        if let Some(obj) = value.as_object_mut() {
            if !obj.contains_key("flow_width") {
                if let Some(old) = obj.remove("flow_side_padding").and_then(|v| v.as_u64()) {
                    let old = old.min(100) as u8;
                    obj.insert("flow_width".into(), serde_json::json!(100 - old));
                }
            }
        }
        let mut settings = serde_json::from_value::<AppSettings>(value).unwrap_or_default();
        settings.sanitize();
        settings
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&settings_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let mut copy = self.clone();
        copy.sanitize();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create settings folder: {e}"))?;
        }
        let mut bytes =
            serde_json::to_vec_pretty(&copy).map_err(|e| format!("cannot encode settings: {e}"))?;
        bytes.push(b'\n');
        atomic_write(path, &bytes)
    }
}

/// Replace a file atomically; falls back to a direct write only if the rename
/// is rejected by an exotic filesystem.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create folder {}: {e}", parent.display()))?;
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            // A reader holding the destination open can block rename on
            // Windows. A direct overwrite is still better than losing changes.
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(path, bytes)
                .map_err(|e| format!("cannot write {} ({rename_err}): {e}", path.display()))
        }
    }
}

pub fn clamp_finite(value: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(lo, hi)
    } else {
        fallback
    }
}

/// Per-user data directory. `KETAB_DATA_DIR` overrides it, which is useful for
/// portable installs and for tests.
pub fn data_dir() -> PathBuf {
    if let Some(over) = std::env::var_os("KETAB_DATA_DIR") {
        if !over.is_empty() {
            return PathBuf::from(over);
        }
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            if !appdata.is_empty() {
                return PathBuf::from(appdata).join("Ketab");
            }
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(profile)
                .join("AppData")
                .join("Roaming")
                .join("Ketab");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Ketab");
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("ketab");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".config").join("ketab");
    }
    PathBuf::from(".ketab")
}

pub fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

#[allow(dead_code)]
pub fn fonts_dir() -> PathBuf {
    data_dir().join("fonts")
}

#[allow(dead_code)]
pub fn library_path() -> PathBuf {
    data_dir().join("library.json")
}

#[allow(dead_code)]
pub fn covers_dir() -> PathBuf {
    data_dir().join("covers")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_fast_and_bounded() {
        let s = AppSettings::default();
        assert!(s.scroll_speed > 1.0);
        assert_eq!(s.pages_per_view, 1);
        assert_eq!(s.flow_columns, 1);
        assert_eq!(s.flow_width, 0);
        assert_eq!(s.flow_width, DEFAULT_FLOW_WIDTH);
        assert_eq!(s.text_contrast, 0);
        assert_eq!(s.text_contrast, DEFAULT_TEXT_CONTRAST);
        assert!(!s.library_enabled, "library must stay opt-in");
        assert_eq!(s.theme, ThemePreset::Day);
        assert_eq!(s.dim_alpha(), 0.0);
    }

    #[test]
    fn sanitize_clamps_and_repairs() {
        let mut s = AppSettings {
            dim_percent: 250,
            text_contrast: 150,
            scroll_speed: f32::NAN,
            pages_per_view: 99,
            flow_columns: 0,
            flow_width: 250,
            font: FontSettings {
                family: "custom:gone".into(),
                size: 4.0,
                line_spacing: 99.0,
                ..Default::default()
            },
            ..Default::default()
        };
        s.sanitize();
        assert_eq!(s.dim_percent, 75);
        assert_eq!(s.text_contrast, 100);
        assert_eq!(s.scroll_speed, 1.8);
        assert_eq!(s.pages_per_view, 8);
        assert_eq!(s.flow_columns, 1);
        assert_eq!(s.flow_width, 100);
        assert_eq!(s.font.family, "serif");
        assert_eq!(s.font.size, 16.0);
        assert_eq!(s.font.line_spacing, 2.6);
    }

    #[test]
    fn round_trip_json_and_partial_file() {
        let dir = std::env::temp_dir().join(format!("ketab-settings-test-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut s = AppSettings::default();
        s.theme = ThemePreset::Custom;
        s.custom_theme.accent = [12, 34, 56];
        s.pages_per_view = 3;
        s.flow_width = 42;
        s.text_contrast = 63;
        s.font.size = 38.0;
        s.font.line_spacing = 1.8;
        s.font.letter_spacing = 0.5;
        s.library_enabled = true;
        s.save_to(&path).unwrap();
        let back = AppSettings::load_from(&path);
        assert_eq!(back, s);
        // Unknown fields and missing new fields must not break loading.
        std::fs::write(&path, br#"{"theme":"night","future_option":42}"#).unwrap();
        let partial = AppSettings::load_from(&path);
        assert_eq!(partial.theme, ThemePreset::Night);
        assert_eq!(partial.pages_per_view, 1);
        assert_eq!(
            partial.flow_width, 0,
            "older settings files without Flow width get the classic layout"
        );
        assert_eq!(partial.flow_columns, 1);
        assert_eq!(
            partial.text_contrast, 0,
            "older settings files get the neutral original contrast"
        );
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(AppSettings::load_from(&path), AppSettings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flow_width_is_persisted_clamped_and_migrates_legacy_padding() {
        let path = std::env::temp_dir().join(format!(
            "ketab-flow-width-test-{}/settings.json",
            std::process::id()
        ));
        // Every in-range percentage survives a save/load round trip.
        for percent in [0, 1, 37, 99, 100] {
            let s = AppSettings {
                flow_width: percent,
                ..Default::default()
            };
            s.save_to(&path).unwrap();
            let back = AppSettings::load_from(&path);
            assert_eq!(back.flow_width, percent, "round trip of {percent}%");
            assert_eq!(back, s);
        }
        // The JSON name is stable and human-editable, and out-of-range values
        // saved by hand are clamped on load rather than rejected.
        std::fs::write(&path, br#"{"flow_width": 0}"#).unwrap();
        assert_eq!(AppSettings::load_from(&path).flow_width, 0);
        std::fs::write(&path, br#"{"flow_width": 150}"#).unwrap();
        assert_eq!(AppSettings::load_from(&path).flow_width, 100);
        let saved = serde_json::to_value(AppSettings {
            flow_width: 64,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(saved["flow_width"], serde_json::json!(64));
        assert!(
            saved.get("flow_side_padding").is_none(),
            "the old padding key is no longer written"
        );
        // A 1.4 settings file using Flow padding migrates: 100% padding was
        // the classic layout (0% width freedom) and 0% padding was maximum
        // freedom (100% width). An explicit flow_width always takes priority.
        std::fs::write(&path, br#"{"flow_side_padding": 100}"#).unwrap();
        assert_eq!(
            AppSettings::load_from(&path).flow_width,
            0,
            "classic 100% padding maps to the classic 0% Flow width"
        );
        std::fs::write(&path, br#"{"flow_side_padding": 0}"#).unwrap();
        assert_eq!(
            AppSettings::load_from(&path).flow_width,
            100,
            "old edge-to-edge padding maps to full width freedom"
        );
        std::fs::write(&path, br#"{"flow_side_padding": 40}"#).unwrap();
        assert_eq!(AppSettings::load_from(&path).flow_width, 60);
        std::fs::write(&path, br#"{"flow_side_padding": 40, "flow_width": 25}"#).unwrap();
        assert_eq!(
            AppSettings::load_from(&path).flow_width,
            25,
            "explicit flow_width wins over the legacy padding key"
        );
        // In-memory sanitising is not only a loading concern: save_to and
        // callers use the same bounds.
        let mut dirty = AppSettings {
            flow_width: u8::MAX,
            ..Default::default()
        };
        dirty.sanitize();
        assert_eq!(dirty.flow_width, 100);
        // save_to sanitises its copy as well.
        AppSettings {
            flow_width: 200,
            ..Default::default()
        }
        .save_to(&path)
        .unwrap();
        assert_eq!(AppSettings::load_from(&path).flow_width, 100);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn text_contrast_persists_clamps_and_changes_only_the_raster_style() {
        let path = std::env::temp_dir().join(format!(
            "ketab-text-contrast-test-{}/settings.json",
            std::process::id()
        ));
        let base_colors = AppSettings {
            theme: ThemePreset::LightSepia,
            ..Default::default()
        }
        .colors();
        for percent in [0u8, 1, 25, 63, 100] {
            let s = AppSettings {
                text_contrast: percent,
                theme: ThemePreset::LightSepia,
                ..Default::default()
            };
            s.save_to(&path).unwrap();
            let back = AppSettings::load_from(&path);
            assert_eq!(back.text_contrast, percent, "round trip of {percent}%");
            assert_eq!(back, s);
            assert_eq!(
                back.colors(),
                base_colors,
                "text contrast must never alter chrome or theme colours"
            );
            assert_eq!(
                back.render_style(),
                back.colors().render_style_with_contrast(percent)
            );
            assert_eq!(back.dim_percent, 0, "contrast and dimmer stay independent");
        }
        let saved = serde_json::to_value(AppSettings {
            text_contrast: 42,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(saved["text_contrast"], serde_json::json!(42));
        std::fs::write(&path, br#"{"text_contrast": 150}"#).unwrap();
        assert_eq!(AppSettings::load_from(&path).text_contrast, 100);
        let mut dirty = AppSettings {
            text_contrast: 101,
            ..Default::default()
        };
        dirty.sanitize();
        assert_eq!(dirty.text_contrast, 100);
        AppSettings {
            text_contrast: 250,
            ..Default::default()
        }
        .save_to(&path)
        .unwrap();
        assert_eq!(AppSettings::load_from(&path).text_contrast, 100);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn custom_font_validation_drops_dangling_family() {
        let mut f = FontSettings {
            family: "custom:abc".into(),
            ..Default::default()
        };
        f.clamp();
        assert_eq!(f.family, "serif");
        f.custom.push(CustomFont {
            id: "abc".into(),
            name: "Test".into(),
            file: "abc.ttf".into(),
        });
        f.family = "abc".into();
        f.clamp();
        assert_eq!(f.family, "abc");
    }

    #[test]
    fn optional_family_keys_survive_clamp_save_load_and_never_alias_custom_ids() {
        use crate::fonts::{BUILTIN_FONTS, GENERIC_FONTS, OPTIONAL_FONTS};
        assert_eq!(
            BUILTIN_FONTS.len(),
            GENERIC_FONTS.len() + OPTIONAL_FONTS.len()
        );
        let path = std::env::temp_dir().join(format!(
            "ketab-optional-font-settings-test-{}/settings.json",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());

        for (key, label) in BUILTIN_FONTS {
            // Built-in keys validate on their own, with no custom font installed.
            let clean = FontSettings {
                family: key.into(),
                ..Default::default()
            };
            let mut clamped = clean.clone();
            clamped.clamp();
            assert_eq!(
                clamped.family, key,
                "{key} ({label}) must survive clamp even without downloaded files"
            );
            // Settings round-trip through JSON and disk unchanged.
            let app = AppSettings {
                font: FontSettings {
                    family: key.into(),
                    size: 39.0,
                    line_spacing: 1.7,
                    letter_spacing: 0.25,
                    paragraph_spacing: 9.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            app.save_to(&path).unwrap();
            let loaded = AppSettings::load_from(&path);
            assert_eq!(loaded, app, "{key} must survive save/load");
            let json = serde_json::to_value(&app).unwrap();
            assert_eq!(json["font"]["family"], key);

            // A hand-edited/legacy custom entry whose id equals a built-in key
            // never hijacks the bare built-in key.
            let colliding = FontSettings {
                family: key.into(),
                custom: vec![CustomFont {
                    id: key.into(),
                    name: "My Imported Font".into(),
                    file: "imported.ttf".into(),
                }],
                ..Default::default()
            };
            let mut colliding_clean = colliding.clone();
            colliding_clean.clamp();
            assert_eq!(
                colliding_clean.family, key,
                "{key} must stay the built-in when a custom id collides"
            );
            let loaded_colliding = AppSettings {
                font: colliding,
                ..Default::default()
            };
            loaded_colliding.save_to(&path).unwrap();
            assert_eq!(AppSettings::load_from(&path).font.family, key);
        }

        // "custom:lora" only selects an imported font with id "lora" when that
        // entry is installed; without it the reference is dangling and repaired.
        let mut dangling = FontSettings {
            family: "custom:lora".into(),
            ..Default::default()
        };
        dangling.clamp();
        assert_eq!(dangling.family, "serif");
        let imported = vec![CustomFont {
            id: "lora".into(),
            name: "Imported Lora".into(),
            file: "lora.ttf".into(),
        }];
        let mut explicit = FontSettings {
            family: "custom:lora".into(),
            custom: imported.clone(),
            ..Default::default()
        };
        explicit.clamp();
        assert_eq!(
            explicit.family, "custom:lora",
            "the explicit custom: prefix still addresses an imported 'lora'"
        );
        // A bare "lora" written by an older version now names the optional
        // family, even when a colliding custom entry is installed.
        let mut legacy_bare = FontSettings {
            family: "lora".into(),
            custom: imported,
            ..Default::default()
        };
        legacy_bare.clamp();
        assert_eq!(legacy_bare.family, "lora");

        // Unknown, misspelled, wrongly cased or non-canonical keys are rejected.
        for bad in [
            "",
            " ",
            "Lora",
            "lora ",
            " eb-garamond",
            "open-sans",
            "ebgaramond",
            "atkinsonhyperlegible",
            "custom:",
            "custom:missing",
        ] {
            let mut f = FontSettings {
                family: bad.into(),
                ..Default::default()
            };
            f.clamp();
            assert_eq!(
                f.family, "serif",
                "{bad:?} must not be accepted as a built-in family"
            );
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
