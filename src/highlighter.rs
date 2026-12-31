//! The compact highlighter palette.
//!
//! Highlighter colours are straight RGB8 and are stored with each mark in the
//! annotation store. This module only owns the picker's small runtime state
//! (active colour, recent custom colours) and paints the floating palette; the
//! reader decides what a chosen colour applies to.

use crate::theme::ThemeColors;
use crate::ui_kit::{self, Icon};
use eframe::egui::{self, Color32, CornerRadius, Response, RichText, Sense, Stroke, StrokeKind};

/// Six balanced highlighter inks that stay readable on light, sepia and dark
/// paper once rendered as a translucent wash.
pub const PRESET_COLORS: [[u8; 3]; 6] = [
    [255, 220, 92],  // sunlit yellow
    [126, 224, 148], // leaf green
    [112, 205, 250], // sky blue
    [255, 148, 188], // rose
    [188, 160, 255], // lilac
    [255, 170, 96],  // apricot
];
pub const DEFAULT_COLOR: [u8; 3] = PRESET_COLORS[0];
const MAX_CUSTOM: usize = 6;

/// The colour a highlight was last painted with, plus the current custom
/// colour being edited in the picker. This is intentionally tiny: the chosen
/// colours themselves live persistently on each highlight.
#[derive(Clone, Debug)]
pub struct HighlighterUi {
    active: [u8; 3],
    custom: Vec<[u8; 3]>,
    picker: [u8; 3],
}

/// What the palette asks the reader to do after one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HighlighterOutcome {
    /// A swatch or the custom Apply button was clicked. The value is the new
    /// active colour; the app applies it to the current selection (if any).
    pub chosen: Option<[u8; 3]>,
    /// The palette was closed with its own Close button.
    pub closed: bool,
}

impl Default for HighlighterUi {
    fn default() -> Self {
        Self::new()
    }
}

impl HighlighterUi {
    pub fn new() -> Self {
        Self {
            active: DEFAULT_COLOR,
            custom: Vec::new(),
            picker: [255, 128, 64],
        }
    }

    pub fn active(&self) -> [u8; 3] {
        self.active
    }

    /// Presets followed by the user's saved custom colours.
    pub fn colors(&self) -> Vec<[u8; 3]> {
        PRESET_COLORS
            .into_iter()
            .chain(self.custom.iter().copied())
            .collect()
    }

    #[cfg(test)]
    pub fn custom_colors(&self) -> &[[u8; 3]] {
        &self.custom
    }

    /// Select an existing colour without applying it to anything.
    pub fn select(&mut self, color: [u8; 3]) {
        self.active = color;
    }

    /// Remember a custom colour (most recent last, deduplicated, bounded).
    /// Preset colours are already in the palette and are not duplicated.
    pub fn remember_custom(&mut self, color: [u8; 3]) {
        if PRESET_COLORS.contains(&color) {
            return;
        }
        self.custom.retain(|c| *c != color);
        self.custom.push(color);
        if self.custom.len() > MAX_CUSTOM {
            let excess = self.custom.len() - MAX_CUSTOM;
            self.custom.drain(..excess);
        }
    }

    /// Paint the floating palette. `anchor_y` is the top coordinate at which
    /// the card should sit (below the toolbar or below the title bar when the
    /// toolbar is collapsed). `selection` is the text that a chosen colour
    /// will highlight, if any.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        colors: &ThemeColors,
        selection: Option<&str>,
        anchor_y: f32,
    ) -> HighlighterOutcome {
        let mut outcome = HighlighterOutcome::default();
        let card = ThemeColors::egui_color(colors.card);
        let border = ThemeColors::with_alpha(colors.muted, 70);
        let frame = egui::Frame::new()
            .fill(card)
            .stroke(Stroke::new(1.0_f32, border))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(egui::Margin::same(14))
            .shadow(ctx.style().visuals.window_shadow);

        egui::Window::new("Highlighter")
            .id(egui::Id::new("ketab-highlighter-palette"))
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .movable(false)
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-12.0, anchor_y))
            .min_width(292.0)
            .max_width(292.0)
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(292.0);
                ui.horizontal(|ui| {
                    let (icon_rect, _) =
                        ui.allocate_exact_size(egui::vec2(18.0, 18.0), Sense::hover());
                    ui_kit::paint_icon(
                        ui.painter(),
                        icon_rect,
                        Icon::Highlighter,
                        ThemeColors::egui_color(colors.accent),
                        1.8,
                    );
                    ui.label(
                        RichText::new("Highlighter")
                            .size(15.0)
                            .strong()
                            .color(ThemeColors::egui_color(colors.text)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui_kit::icon_button(
                            ui,
                            Icon::Close,
                            "Close highlighter (H or Esc)",
                            false,
                            true,
                            colors,
                        )
                        .clicked()
                        {
                            outcome.closed = true;
                        }
                        // A live chip of the current ink makes the active choice obvious.
                        let (chip, _) =
                            ui.allocate_exact_size(egui::vec2(18.0, 18.0), Sense::hover());
                        paint_swatch(ui.painter(), chip, self.active, true, colors, 1.0);
                    });
                });
                ui.add_space(3.0);
                match selection {
                    Some(text) if !text.trim().is_empty() => {
                        let snippet = one_line_preview(text, 64);
                        ui.label(
                            RichText::new(format!("Selected: \u{201c}{snippet}\u{201d}"))
                                .size(12.0)
                                .color(ThemeColors::egui_color(colors.muted)),
                        );
                        ui.label(
                            RichText::new("Pick an ink to highlight it.")
                                .size(12.0)
                                .color(ThemeColors::egui_color(colors.text)),
                        );
                    }
                    _ => {
                        ui.label(
                            RichText::new("Drag over text to select it, then pick an ink.")
                                .size(12.0)
                                .color(ThemeColors::egui_color(colors.muted)),
                        );
                    }
                }
                ui.add_space(9.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 7.0;
                    for rgb in PRESET_COLORS {
                        let selected = rgb == self.active;
                        if swatch_button(ui, rgb, selected, colors)
                            .on_hover_text(format!("{}  {}", color_name(rgb), hex_color(rgb)))
                            .clicked()
                        {
                            self.active = rgb;
                            outcome.chosen = Some(rgb);
                        }
                    }
                });
                if !self.custom.is_empty() {
                    ui.add_space(7.0);
                    ui.label(
                        RichText::new("YOUR COLOURS")
                            .size(9.5)
                            .strong()
                            .color(ThemeColors::egui_color(colors.muted)),
                    );
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 7.0;
                        for rgb in self.custom.clone() {
                            let selected = rgb == self.active;
                            if swatch_button(ui, rgb, selected, colors)
                                .on_hover_text(format!("Custom  {}", hex_color(rgb)))
                                .clicked()
                            {
                                self.active = rgb;
                                outcome.chosen = Some(rgb);
                            }
                        }
                    });
                }
                ui.add_space(9.0);
                ui.separator();
                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Custom colour")
                            .size(12.0)
                            .color(ThemeColors::egui_color(colors.text)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui_kit::button(
                            ui,
                            if selection.is_some() {
                                "Highlight"
                            } else {
                                "Use ink"
                            },
                            Some(Icon::Highlighter),
                            false,
                            true,
                            colors,
                        )
                        .on_hover_text("Apply this custom colour")
                        .clicked()
                        {
                            self.active = self.picker;
                            self.remember_custom(self.picker);
                            outcome.chosen = Some(self.picker);
                        }
                        ui.color_edit_button_srgb(&mut self.picker);
                    });
                });
                ui.add_space(2.0);
                ui.label(
                    RichText::new("Click the colour square to mix your own ink.")
                        .size(11.0)
                        .color(ThemeColors::egui_color(colors.muted)),
                );
            });
        outcome
    }
}

/// Compact one-line preview of selected text for the palette.
fn one_line_preview(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut pending_space = false;
    let mut truncated = false;
    for c in text.chars() {
        if c.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if count >= max_chars {
            truncated = true;
            break;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
            count += 1;
        }
        out.push(c);
        count += 1;
    }
    if truncated {
        out.push('\u{2026}');
    }
    out
}

pub fn hex_color(rgb: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

/// Friendly swatch tooltip name; custom colours get a readable hex instead.
fn color_name(rgb: [u8; 3]) -> &'static str {
    match rgb {
        [255, 220, 92] => "Sunlit yellow",
        [126, 224, 148] => "Leaf green",
        [112, 205, 250] => "Sky blue",
        [255, 148, 188] => "Rose",
        [188, 160, 255] => "Lilac",
        [255, 170, 96] => "Apricot",
        _ => "Custom",
    }
}

fn swatch_button(
    ui: &mut egui::Ui,
    rgb: [u8; 3],
    selected: bool,
    colors: &ThemeColors,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(30.0, 30.0), Sense::click());
    let hover = response.hovered();
    let halo = if selected {
        ThemeColors::egui_color(colors.accent)
    } else if hover {
        ThemeColors::with_alpha(colors.muted, 140)
    } else {
        Color32::TRANSPARENT
    };
    if halo != Color32::TRANSPARENT {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(10),
            Stroke::new(if selected { 2.0_f32 } else { 1.0_f32 }, halo),
            StrokeKind::Inside,
        );
    }
    paint_swatch(
        ui.painter(),
        rect.shrink2(egui::vec2(4.0, 4.0)),
        rgb,
        selected,
        colors,
        1.2,
    );
    if selected {
        // A small contrasting check mark marks the active ink.
        let ink = if crate::theme::luma(rgb) > 0.55 {
            Color32::from_rgb(34, 30, 22)
        } else {
            Color32::WHITE
        };
        let p = ui.painter();
        let c = rect.center();
        let pts = vec![
            egui::pos2(c.x - 5.2, c.y + 0.2),
            egui::pos2(c.x - 1.4, c.y + 4.0),
            egui::pos2(c.x + 5.6, c.y - 3.6),
        ];
        p.add(egui::Shape::line(pts, Stroke::new(1.9_f32, ink)));
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, hex_color(rgb))
    });
    response
}

/// Paint a rounded colour chip with a subtle outline so pale inks remain
/// visible on a white card and dark inks on a night card.
fn paint_swatch(
    painter: &egui::Painter,
    rect: egui::Rect,
    rgb: [u8; 3],
    _selected: bool,
    colors: &ThemeColors,
    border_alpha: f32,
) {
    painter.rect_filled(
        rect,
        CornerRadius::same(6),
        Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(
            1.0_f32,
            ThemeColors::with_alpha(colors.muted, (border_alpha * 120.0) as u8),
        ),
        StrokeKind::Inside,
    );
}

/// Translucent highlighter wash placed over text. Light paper uses a slightly
/// lighter wash; dark themes use a bit more colour so it stays visible without
/// clouding the light ink.
pub fn wash_color(rgb: [u8; 3], colors: &ThemeColors) -> Color32 {
    let alpha = if colors.paper_is_dark() { 96 } else { 88 };
    ThemeColors::with_alpha(rgb, alpha)
}

/// Selection wash: deliberately distinct from the highlighter palette so it is
/// always clear what is selected and what has already been marked.
pub fn selection_color(colors: &ThemeColors) -> Color32 {
    let accent = colors.accent;
    if colors.paper_is_dark() {
        ThemeColors::with_alpha(accent, 120)
    } else {
        ThemeColors::with_alpha(accent, 92)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_distinct_readable_inks_and_custom_colors_are_remembered_once() {
        let mut ui = HighlighterUi::new();
        assert_eq!(ui.active(), DEFAULT_COLOR);
        assert_eq!(ui.colors().len(), 6);
        for (i, a) in PRESET_COLORS.iter().enumerate() {
            assert!(
                a.iter().any(|c| *c > 150),
                "presets are light enough to be visible: {a:?}"
            );
            for b in &PRESET_COLORS[i + 1..] {
                assert_ne!(a, b);
            }
        }
        ui.remember_custom([12, 34, 56]);
        ui.remember_custom([12, 34, 56]);
        assert_eq!(ui.custom_colors(), &[[12, 34, 56]]);
        ui.remember_custom(DEFAULT_COLOR);
        assert_eq!(
            ui.custom_colors().len(),
            1,
            "presets are not duplicated into custom slots"
        );
        for n in 0..10u8 {
            ui.remember_custom([n, n + 20, n + 40]);
        }
        assert_eq!(ui.custom_colors().len(), MAX_CUSTOM);
        assert_eq!(
            ui.custom_colors().last(),
            Some(&[9, 29, 49]),
            "most recent custom ink is kept"
        );
        assert_eq!(ui.colors().len(), 6 + MAX_CUSTOM);
        ui.select([9, 29, 49]);
        assert_eq!(ui.active(), [9, 29, 49]);
    }

    #[test]
    fn preview_and_hex_are_compact_and_predictable() {
        assert_eq!(hex_color([255, 0, 16]), "#FF0010");
        assert_eq!(
            one_line_preview("  Hello\n\tbright   world  ", 64),
            "Hello bright world"
        );
        assert_eq!(one_line_preview("abcdefghij", 4), "abcd\u{2026}");
        assert_eq!(color_name(PRESET_COLORS[0]), "Sunlit yellow");
        assert_eq!(color_name([1, 2, 3]), "Custom");
        let light = ThemeColors::preset(crate::theme::ThemePreset::Day);
        let dark = ThemeColors::preset(crate::theme::ThemePreset::Night);
        assert!(light.paper_is_dark() == false && dark.paper_is_dark());
        assert_ne!(
            wash_color(DEFAULT_COLOR, &light),
            wash_color(DEFAULT_COLOR, &dark)
        );
    }

    #[test]
    fn palette_paints_headlessly_with_and_without_a_selection() {
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(crate::theme::ThemePreset::Day);
        let mut ui = HighlighterUi::new();
        for (n, text) in [None, Some("A short passage")].into_iter().enumerate() {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 700.0),
                )),
                ..Default::default()
            };
            let mut out = HighlighterOutcome::default();
            let _ = ctx.run(input, |ctx| {
                out = ui.show(ctx, &colors, text, 96.0);
            });
            assert_eq!(
                out,
                HighlighterOutcome::default(),
                "pass {n} without clicks must not choose or close"
            );
        }
    }
}
