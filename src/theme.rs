//! Colour themes shared by the application chrome and the document renderer.
//!
//! `ThemeColors` is persisted in settings; `RenderStyle` is the small,
//! hashable subset passed to raster workers so PDF/EPUB text and paper can be
//! rendered directly in the selected palette instead of being tinted after the
//! fact (which would also tint embedded photographs).

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreset {
    #[default]
    Day,
    Night,
    LightSepia,
    DarkSepia,
    Custom,
}

impl ThemePreset {
    pub const ALL: [ThemePreset; 5] = [
        ThemePreset::Day,
        ThemePreset::Night,
        ThemePreset::LightSepia,
        ThemePreset::DarkSepia,
        ThemePreset::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ThemePreset::Day => "Day",
            ThemePreset::Night => "Night",
            ThemePreset::LightSepia => "Light sepia",
            ThemePreset::DarkSepia => "Dark sepia",
            ThemePreset::Custom => "Custom",
        }
    }
}

/// Every editable colour of the application. Colours are straight RGB8.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeColors {
    /// Space behind the pages.
    pub app_bg: [u8; 3],
    /// Toolbars, status bar and dialogs.
    pub chrome: [u8; 3],
    /// Cards, inputs and raised surfaces.
    pub card: [u8; 3],
    /// Primary text on the chrome.
    pub text: [u8; 3],
    /// Secondary text and captions on the chrome.
    pub muted: [u8; 3],
    /// Selection, links and focus rings.
    pub accent: [u8; 3],
    /// Paper colour of rendered pages.
    pub paper: [u8; 3],
    /// Default ink colour for reflowable/vector text.
    pub ink: [u8; 3],
}

impl Default for ThemeColors {
    fn default() -> Self {
        Self::preset(ThemePreset::Day)
    }
}

impl ThemeColors {
    pub const fn preset(preset: ThemePreset) -> Self {
        match preset {
            ThemePreset::Day => Self {
                app_bg: [226, 231, 237],
                chrome: [246, 247, 249],
                card: [255, 255, 255],
                text: [27, 35, 46],
                muted: [96, 111, 128],
                accent: [37, 99, 235],
                paper: [255, 255, 255],
                ink: [24, 24, 27],
            },
            ThemePreset::Night => Self {
                app_bg: [10, 12, 16],
                chrome: [19, 22, 28],
                card: [29, 34, 43],
                text: [232, 235, 241],
                muted: [148, 159, 176],
                accent: [232, 171, 92],
                paper: [24, 25, 29],
                ink: [221, 214, 200],
            },
            ThemePreset::LightSepia => Self {
                app_bg: [215, 201, 173],
                chrome: [241, 230, 208],
                card: [251, 244, 229],
                text: [62, 46, 31],
                muted: [129, 106, 79],
                accent: [155, 83, 39],
                paper: [246, 235, 211],
                ink: [66, 47, 28],
            },
            ThemePreset::DarkSepia => Self {
                app_bg: [17, 13, 10],
                chrome: [30, 23, 18],
                card: [43, 33, 25],
                text: [238, 224, 204],
                muted: [170, 150, 125],
                accent: [217, 154, 88],
                paper: [34, 27, 21],
                ink: [225, 207, 178],
            },
            ThemePreset::Custom => Self::preset(ThemePreset::Day),
        }
    }

    /// Effective palette for a preset/custom selection.
    pub fn resolve(preset: ThemePreset, custom: &ThemeColors) -> Self {
        match preset {
            ThemePreset::Custom => *custom,
            other => Self::preset(other),
        }
    }

    #[allow(dead_code)]
    pub fn render_style(&self) -> RenderStyle {
        RenderStyle {
            paper: self.paper,
            ink: self.ink,
        }
    }

    /// Raster palette with the reader's text-contrast strength applied.
    ///
    /// `text_contrast` is 0..=100. At 0 the palette is byte-for-byte the
    /// original theme. Increasing it moves only the ink endpoint towards pure
    /// black (dark-on-light themes) or pure white (light-on-dark themes), using
    /// the actual relative luminance of paper and ink rather than the chrome
    /// background. Paper stays untouched, so sepia warmth and dark-theme
    /// softness are preserved; antialiased edges gain separation because every
    /// neutral shade between ink and paper is stretched with the endpoint.
    pub fn render_style_with_contrast(&self, text_contrast: u8) -> RenderStyle {
        let strength = text_contrast.min(100) as f32 / 100.0;
        let ink = if strength <= 0.0 {
            self.ink
        } else {
            let paper_l = relative_luminance(self.paper);
            let ink_l = relative_luminance(self.ink);
            let target = if paper_l > ink_l || (paper_l == ink_l && paper_l >= 0.5) {
                [0, 0, 0]
            } else {
                [255, 255, 255]
            };
            mix_rgb(self.ink, target, strength)
        };
        RenderStyle {
            paper: self.paper,
            ink,
        }
    }

    /// Relative luminance (0..1) used to decide whether overlays and icons
    /// need light or dark foregrounds.
    pub fn is_dark(&self) -> bool {
        luma(self.app_bg) < 0.45
    }

    #[allow(dead_code)]
    pub fn paper_is_dark(&self) -> bool {
        luma(self.paper) < 0.45
    }

    pub fn egui_color(rgb: [u8; 3]) -> eframe::egui::Color32 {
        eframe::egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2])
    }

    pub fn with_alpha(rgb: [u8; 3], alpha: u8) -> eframe::egui::Color32 {
        eframe::egui::Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], alpha)
    }
}

/// Perceptual-ish luminance of an sRGB colour (0..1, gamma-encoded weights).
pub fn luma(rgb: [u8; 3]) -> f32 {
    (0.2126 * rgb[0] as f32 + 0.7152 * rgb[1] as f32 + 0.0722 * rgb[2] as f32) / 255.0
}

/// WCAG relative luminance of an sRGB colour, in `0..=1`.
pub fn relative_luminance(rgb: [u8; 3]) -> f32 {
    fn linear(channel: u8) -> f32 {
        let s = channel as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(rgb[0]) + 0.7152 * linear(rgb[1]) + 0.0722 * linear(rgb[2])
}

/// WCAG contrast ratio between two opaque colours (1.0..=21.0).
#[cfg(test)]
pub fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f32 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Blend two RGB colours; `t = 0` returns `a`, `t = 1` returns `b`.
pub fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| -> u8 {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2])]
}

/// Small, copyable palette handed to raster workers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RenderStyle {
    pub paper: [u8; 3],
    pub ink: [u8; 3],
}

impl Default for RenderStyle {
    fn default() -> Self {
        Self {
            paper: [255, 255, 255],
            ink: [24, 22, 20],
        }
    }
}

impl RenderStyle {
    #[allow(dead_code)]
    pub const fn new(paper: [u8; 3], ink: [u8; 3]) -> Self {
        Self { paper, ink }
    }

    #[inline]
    pub fn paper_rgba(&self) -> [u8; 4] {
        [self.paper[0], self.paper[1], self.paper[2], 255]
    }

    /// Map an achromatic (black/grey/white) source colour onto the theme.
    /// `t = 0` is the darkest original ink (maps to `ink`), `t = 1` is white
    /// paper (maps to `paper`). Keeps antialiasing tints intact.
    #[inline]
    pub fn map_ink(&self, rgb: [u8; 3]) -> [u8; 3] {
        let l = luma(rgb);
        mix_rgb(self.ink, self.paper, l)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_have_expected_lightness() {
        assert!(luma(ThemeColors::preset(ThemePreset::Day).paper) > 0.8);
        assert!(luma(ThemeColors::preset(ThemePreset::Night).paper) < 0.2);
        assert!(luma(ThemeColors::preset(ThemePreset::LightSepia).paper) > 0.7);
        assert!(luma(ThemeColors::preset(ThemePreset::DarkSepia).paper) < 0.2);
    }

    #[test]
    fn ink_mapping_preserves_contrast() {
        let s = RenderStyle::new([245, 235, 210], [50, 35, 20]);
        assert_eq!(s.map_ink([0, 0, 0]), [50, 35, 20]);
        assert_eq!(s.map_ink([255, 255, 255]), [245, 235, 210]);
        let mid = s.map_ink([128, 128, 128]);
        assert!(mid[0] > 50 && mid[0] < 245);
    }

    #[test]
    fn custom_theme_is_used_only_for_custom_preset() {
        let mut custom = ThemeColors::preset(ThemePreset::Night);
        custom.accent = [1, 2, 3];
        assert_eq!(
            ThemeColors::resolve(ThemePreset::Custom, &custom).accent,
            [1, 2, 3]
        );
        assert_ne!(
            ThemeColors::resolve(ThemePreset::Day, &custom).accent,
            [1, 2, 3]
        );
    }

    #[test]
    fn text_contrast_moves_only_ink_monotonically_and_preserves_paper() {
        for preset in [
            ThemePreset::Day,
            ThemePreset::Night,
            ThemePreset::LightSepia,
            ThemePreset::DarkSepia,
        ] {
            let colors = ThemeColors::preset(preset);
            let base = colors.render_style();
            assert_eq!(
                colors.render_style_with_contrast(0),
                base,
                "{preset:?}: 0% must be the original palette"
            );
            let mut last_ratio = contrast_ratio(base.paper, base.ink);
            for strength in [1u8, 10, 25, 50, 75, 100] {
                let styled = colors.render_style_with_contrast(strength);
                assert_eq!(
                    styled.paper, colors.paper,
                    "{preset:?}: paper warmth must stay untouched"
                );
                let ratio = contrast_ratio(styled.paper, styled.ink);
                assert!(
                    ratio >= last_ratio - 1e-4,
                    "{preset:?} {strength}%: contrast fell {last_ratio} -> {ratio}"
                );
                last_ratio = ratio;
            }
            let full = colors.render_style_with_contrast(100);
            let dark_target = relative_luminance(colors.paper) > relative_luminance(colors.ink);
            assert_eq!(
                full.ink,
                if dark_target {
                    [0, 0, 0]
                } else {
                    [255, 255, 255]
                },
                "{preset:?}: 100% should reach the stronger endpoint"
            );
            assert!(
                contrast_ratio(full.paper, full.ink) >= 16.5,
                "{preset:?}: full strength must be sharply contrasted: {}",
                contrast_ratio(full.paper, full.ink)
            );
            assert_ne!(full, base);
        }
        // 100% targets the true opposite extreme, giving Day/Sepia black ink
        // and Night/Dark sepia white ink.
        assert_eq!(
            ThemeColors::preset(ThemePreset::LightSepia)
                .render_style_with_contrast(100)
                .ink,
            [0, 0, 0]
        );
        assert_eq!(
            ThemeColors::preset(ThemePreset::Night)
                .render_style_with_contrast(100)
                .ink,
            [255, 255, 255]
        );
        // Out-of-range hand-edited values clamp to full strength.
        assert_eq!(
            ThemeColors::preset(ThemePreset::Day).render_style_with_contrast(250),
            ThemeColors::preset(ThemePreset::Day).render_style_with_contrast(100)
        );
    }

    #[test]
    fn contrast_uses_actual_ink_polarity_for_custom_palettes() {
        let mut custom = ThemeColors::preset(ThemePreset::Day);
        custom.paper = [30, 32, 36];
        custom.ink = [210, 200, 180];
        custom.app_bg = [245, 245, 245]; // light chrome must not invert the page polarity
        let styled = custom.render_style_with_contrast(100);
        assert_eq!(styled.ink, [255, 255, 255]);
        assert_eq!(styled.paper, custom.paper);
        // Tinted modern inks converge to the correct extreme without changing the paper.
        let light = ThemeColors::render_style_with_contrast(
            &ThemeColors::preset(ThemePreset::LightSepia),
            50,
        );
        assert!(light.ink[0] < 66 && light.ink[1] < 47 && light.ink[2] < 28);
        let dark =
            ThemeColors::render_style_with_contrast(&ThemeColors::preset(ThemePreset::Night), 50);
        assert!(dark.ink[0] > 221 && dark.ink[1] > 214 && dark.ink[2] > 200);
        // Endpoint change stretches neutral antialias shades while paper stays fixed.
        let base = ThemeColors::preset(ThemePreset::Day).render_style();
        let strong = ThemeColors::preset(ThemePreset::Day).render_style_with_contrast(100);
        let edge0 = base.map_ink([128, 128, 128]);
        let edge1 = strong.map_ink([128, 128, 128]);
        assert_eq!(base.map_ink([255, 255, 255]), base.paper);
        assert_eq!(strong.map_ink([255, 255, 255]), strong.paper);
        assert!(
            luma(edge1) < luma(edge0),
            "dark ink edges should get stronger: {edge0:?} -> {edge1:?}"
        );
    }
}
