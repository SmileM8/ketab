//! Dedicated compact "Text settings" popup for quick EPUB typography tuning.
//!
//! The popup edits `AppSettings::font` in place and reports what happened
//! through [`TextSettingsOutcome`]. It never saves, reflows or touches files:
//! the caller owns those side effects. The window fade is UI-only state kept
//! in [`TextSettingsUi`] and is deliberately not persisted in settings.

use crate::settings::{clamp_finite, AppSettings, CustomFont};
use crate::theme::{luma, mix_rgb, ThemeColors};
use eframe::egui;

const BUILTIN_FONTS: [(&str, &str); 3] = [("serif", "Serif"), ("sans", "Sans Serif"), ("mono", "Monospace")];
const DEFAULT_FAMILY: &str = "serif";
const DEFAULT_SIZE: f32 = 30.0;
const DEFAULT_LINE_SPACING: f32 = 1.42;
const DEFAULT_LETTER_SPACING: f32 = 0.0;
const DEFAULT_PARAGRAPH_SPACING: f32 = 4.0;
const DEFAULT_FADE_PERCENT: u8 = 94;
const MIN_FADE_PERCENT: u8 = 45;
const MAX_FADE_PERCENT: u8 = 100;
/// Values closer than this are treated as the same setting, as in `FontSettings::layout_eq`.
const EPSILON: f32 = 1e-4;

// Compact layout: 344 pt of content + 24 pt horizontal padding + 2 pt stroke.
const CONTENT_WIDTH: f32 = 344.0;
const LABEL_COL_W: f32 = 120.0;
const NUM_COL_W: f32 = 64.0;
const ROW_H: f32 = 22.0;
const COL_GAP: f32 = 6.0;
const ANCHOR_RIGHT: f32 = -14.0;
const ANCHOR_TOP_MAX: f32 = 92.0;
const EDGE_MARGIN: f32 = 8.0;
/// Outer width: content + frame padding + border on both sides.
const POPUP_WIDTH: f32 = CONTENT_WIDTH + 2.0 * (12.0 + 1.0);
/// Measured egui 0.31 outer heights, rounded up, with and without a status line.
const POPUP_HEIGHT: f32 = 310.0;
const POPUP_HEIGHT_WITH_STATUS: f32 = 338.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextSettingsOutcome {
    /// Any font setting changed; the caller should save settings.
    pub changed: bool,
    /// Family, size, line/letter/paragraph spacing changed; reflow the EPUB.
    pub typography_changed: bool,
}

/// Fade state that survives closing and reopening the popup.
pub struct TextSettingsUi {
    fade_percent: u8,
}

impl Default for TextSettingsUi {
    fn default() -> Self { Self::new() }
}

impl TextSettingsUi {
    pub fn new() -> Self { Self { fade_percent: DEFAULT_FADE_PERCENT } }

    /// Current window opacity, `0.45..=1.0`. Default is `0.94`.
    pub fn opacity(&self) -> f32 { self.fade_percent as f32 / 100.0 }

    /// Current window opacity as a whole percentage, `45..=100`.
    #[allow(dead_code)]
    pub fn fade_percent(&self) -> u8 { self.fade_percent }

    /// Changes only the popup's transparency. Never touches settings or flags.
    #[allow(dead_code)]
    fn set_fade_percent(&mut self, percent: u8) { self.fade_percent = percent.clamp(MIN_FADE_PERCENT, MAX_FADE_PERCENT); }

    /// Shows the "Text settings" popup when `*open` is true and returns what
    /// the caller has to persist/reflow. `font_label` is the resolved friendly
    /// name of the font currently in use; `status` is an optional short notice.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        open: &mut bool,
        settings: &mut AppSettings,
        colors: &ThemeColors,
        font_label: &str,
        status: Option<&str>,
    ) -> TextSettingsOutcome {
        let mut out = TextSettingsOutcome::default();
        if !*open { return out; }
        let fade = self.opacity().clamp(0.0, 1.0);
        let screen = ctx.screen_rect();
        let has_status = status.is_some_and(|text| !text.trim().is_empty());
        let height = if has_status { POPUP_HEIGHT_WITH_STATUS } else { POPUP_HEIGHT };
        // Right side below the toolbar. On the 420 pt minimum-height window
        // with a status notice, slide up just enough to keep it all on screen.
        let top = (screen.height() - height - EDGE_MARGIN).clamp(EDGE_MARGIN, ANCHOR_TOP_MAX);
        // Explicit top-left: a fresh anchored Window would jump after its first pass.
        let left = (screen.right() + ANCHOR_RIGHT - POPUP_WIDTH).max(EDGE_MARGIN);

        let mut draft = TypographyDraft::from_settings(settings);
        let mut edited = false;
        let mut reset_clicked = false;
        let mut close_requested = false;

        // egui 0.31 paints the native title bar and frame with the Area's style
        // after the content closure, so Ui::set_opacity cannot reach them.
        // Temporarily fade the title-bar colours in the context style and bake
        // `fade` into the custom frame. In the closure both styles are restored
        // at once, then all content is faded once with Ui::set_opacity.
        let original_style = ctx.style();
        let mut faded_style = (*original_style).clone();
        fade_title_bar(&mut faded_style.visuals, fade);
        // egui repaints the header in the window fill; skip that double blend.
        faded_style.visuals.window_highlight_topmost = false;
        ctx.set_style(faded_style);

        egui::Window::new("Text settings")
            .open(open).fixed_pos(egui::pos2(left, top)).resizable(false).collapsible(false)
            .title_bar(true).fade_in(false)
            .frame(popup_frame(colors, fade))
            .show(ctx, |ui| {
                ctx.set_style(original_style.clone());
                ui.style_mut().visuals = original_style.visuals.clone();
                ui.set_opacity(fade);
                ui.set_width(CONTENT_WIDTH);
                let spacing = ui.spacing_mut();
                spacing.item_spacing = egui::vec2(8.0, 6.0);
                spacing.button_padding = egui::vec2(10.0, 4.0);
                spacing.interact_size.y = ROW_H;

                if let Some(status) = status.map(str::trim).filter(|s| !s.is_empty()) {
                    status_line(ui, colors, status);
                }
                let mut chosen_family: Option<String> = None;
                font_family_row(ui, colors, &draft.family, &settings.font.custom, &mut chosen_family);
                if let Some(key) = chosen_family { draft.family = key; edited = true; }
                font_caption(ui, colors, font_label, &settings.font.family, &settings.font.custom);

                divider(ui, colors);
                edited |= value_row(ui, colors, "Font size", &mut draft.size, &SIZE_SPEC);
                edited |= value_row(ui, colors, "Line spacing", &mut draft.line_spacing, &LINE_SPEC);
                edited |= value_row(ui, colors, "Letter spacing", &mut draft.letter_spacing, &LETTER_SPEC);
                edited |= value_row(ui, colors, "Paragraph spacing", &mut draft.paragraph_spacing, &PARAGRAPH_SPEC);
                caption(ui, colors, "EPUB text reflows as you adjust. PDFs keep their layout.");

                divider(ui, colors);
                // Fade is bound to UI-only state and deliberately excluded from `edited`.
                let _fade_changed = fade_row(ui, colors, &mut self.fade_percent);

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    reset_clicked |= ui.add(secondary_button(colors, "Reset text")).clicked();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close_requested |= ui.add(primary_button(colors, "Done")).clicked();
                    });
                });
            });

        ctx.set_style(original_style);
        if close_requested { *open = false; }
        if reset_clicked {
            out = reset_typography(settings);
        } else if edited {
            out = apply_changes(settings, &draft);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// State transitions (pure, no egui)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct TypographyDraft {
    family: String,
    size: f32,
    line_spacing: f32,
    letter_spacing: f32,
    paragraph_spacing: f32,
}

impl TypographyDraft {
    /// Widgets edit a draft so simply drawing the popup can never dirty
    /// settings. Values are sanitised for display even if the stored ones are
    /// stale or malformed.
    fn from_settings(settings: &AppSettings) -> Self {
        let font = &settings.font;
        Self {
            family: font.family.clone(),
            size: clamp_finite(font.size, 16.0, 64.0, DEFAULT_SIZE),
            line_spacing: clamp_finite(font.line_spacing, 1.0, 2.6, DEFAULT_LINE_SPACING),
            letter_spacing: clamp_finite(font.letter_spacing, -1.0, 4.0, DEFAULT_LETTER_SPACING),
            paragraph_spacing: clamp_finite(font.paragraph_spacing, 0.0, 32.0, DEFAULT_PARAGRAPH_SPACING),
        }
    }
}

fn nearly_equal(a: f32, b: f32) -> bool { (a - b).abs() < EPSILON }

/// Applies an edited typography draft, clamping every number and accepting
/// only installed families. Returns changed flags only for real differences.
fn apply_changes(settings: &mut AppSettings, draft: &TypographyDraft) -> TextSettingsOutcome {
    let mut typography_changed = false;
    let font = &mut settings.font;
    apply_number(&mut font.size, draft.size, 16.0, 64.0, DEFAULT_SIZE, &mut typography_changed);
    apply_number(&mut font.line_spacing, draft.line_spacing, 1.0, 2.6, DEFAULT_LINE_SPACING, &mut typography_changed);
    apply_number(&mut font.letter_spacing, draft.letter_spacing, -1.0, 4.0, DEFAULT_LETTER_SPACING, &mut typography_changed);
    apply_number(&mut font.paragraph_spacing, draft.paragraph_spacing, 0.0, 32.0, DEFAULT_PARAGRAPH_SPACING, &mut typography_changed);
    // Re-selecting the current family is a no-op, including legacy bare custom
    // ids that match a `custom:<id>` key. Unknown names are ignored.
    if !family_matches(&font.family, &draft.family) && family_selectable(&draft.family, &font.custom) {
        font.family = draft.family.clone();
        typography_changed = true;
    }
    TextSettingsOutcome { changed: typography_changed, typography_changed }
}

/// Writes a clamped, finite value only when it really differs from the saved one.
fn apply_number(current: &mut f32, edited: f32, lo: f32, hi: f32, fallback: f32, changed: &mut bool) {
    let value = clamp_finite(edited, lo, hi, fallback);
    if !nearly_equal(*current, value) {
        *current = value;
        *changed = true;
    }
}

/// Restores only the typography defaults. The custom font list, every other
/// setting and the popup fade are left untouched.
fn reset_typography(settings: &mut AppSettings) -> TextSettingsOutcome {
    let font = &mut settings.font;
    let differs = font.family != DEFAULT_FAMILY
        || !nearly_equal(font.size, DEFAULT_SIZE)
        || !nearly_equal(font.line_spacing, DEFAULT_LINE_SPACING)
        || !nearly_equal(font.letter_spacing, DEFAULT_LETTER_SPACING)
        || !nearly_equal(font.paragraph_spacing, DEFAULT_PARAGRAPH_SPACING);
    if !differs { return TextSettingsOutcome::default(); }
    font.family = DEFAULT_FAMILY.to_owned();
    font.size = DEFAULT_SIZE;
    font.line_spacing = DEFAULT_LINE_SPACING;
    font.letter_spacing = DEFAULT_LETTER_SPACING;
    font.paragraph_spacing = DEFAULT_PARAGRAPH_SPACING;
    TextSettingsOutcome { changed: true, typography_changed: true }
}

/// Whether `stored` refers to the same font as a combo key ("serif", "sans",
/// "mono" or "custom:<id>"). Bare custom ids written by older versions match.
fn family_matches(stored: &str, key: &str) -> bool {
    match key.strip_prefix("custom:") {
        Some(id) => stored == key || stored == id,
        None => stored == key,
    }
}

fn family_selectable(key: &str, custom: &[CustomFont]) -> bool {
    if BUILTIN_FONTS.iter().any(|(name, _)| *name == key) { return true; }
    match key.strip_prefix("custom:") {
        Some(id) => custom.iter().any(|entry| !id.is_empty() && entry.id == id),
        None => false,
    }
}

fn selected_custom<'a>(family: &str, custom: &'a [CustomFont]) -> Option<&'a CustomFont> {
    if BUILTIN_FONTS.iter().any(|(key, _)| *key == family) { return None; }
    let id = family.strip_prefix("custom:").unwrap_or(family);
    if id.is_empty() { return None; }
    custom.iter().find(|entry| entry.id == id)
}

fn family_display_name<'a>(family: &'a str, custom: &'a [CustomFont]) -> &'a str {
    for (key, label) in BUILTIN_FONTS {
        if family == key { return label; }
    }
    match selected_custom(family, custom) {
        Some(entry) if !entry.name.trim().is_empty() => entry.name.trim(),
        Some(_) => "Custom font",
        None => "Unavailable font",
    }
}

fn elide(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars { return text.to_string(); }
    let mut short: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    short.push('…');
    short
}

// ---------------------------------------------------------------------------
// Theme-aware painting and compact controls
// ---------------------------------------------------------------------------

fn rgb(rgb: [u8; 3]) -> egui::Color32 { ThemeColors::egui_color(rgb) }

fn secondary(colors: &ThemeColors) -> [u8; 3] {
    // Captions lean towards body text so they survive the translucent fade.
    mix_rgb(colors.muted, colors.text, 0.35)
}

fn on_accent(colors: &ThemeColors) -> egui::Color32 {
    if luma(colors.accent) > 0.58 { egui::Color32::from_rgb(22, 24, 28) } else { egui::Color32::from_rgb(255, 255, 255) }
}

/// Fades the colours egui's native title bar uses: its text through the
/// override colour and its close button through the interactive foregrounds.
fn fade_title_bar(visuals: &mut egui::Visuals, fade: f32) {
    let fade = fade.clamp(0.0, 1.0);
    let title = visuals.text_color().gamma_multiply(fade);
    visuals.override_text_color = Some(title);
    for widget in [&mut visuals.widgets.inactive, &mut visuals.widgets.hovered, &mut visuals.widgets.active] {
        widget.fg_stroke.color = widget.fg_stroke.color.gamma_multiply(fade);
    }
}

/// Translucent, theme-aware frame. Alpha is baked into fill, border and shadow
/// so the page behind stays visible through the popup at low fade values.
fn popup_frame(colors: &ThemeColors, fade: f32) -> egui::Frame {
    let fade = fade.clamp(0.0, 1.0);
    let alpha = (fade * 255.0).round() as u8;
    let border = mix_rgb(colors.card, colors.text, 0.20);
    let shadow_strength = if colors.is_dark() { 104.0 } else { 48.0 };
    let shadow_alpha = (shadow_strength * fade).round().clamp(0.0, 255.0) as u8;
    egui::Frame::new().fill(ThemeColors::with_alpha(colors.card, alpha))
        .stroke(egui::Stroke::new(1.0_f32, ThemeColors::with_alpha(border, alpha)))
        .corner_radius(egui::CornerRadius::same(10)).inner_margin(egui::Margin::symmetric(12, 8))
        .shadow(egui::epaint::Shadow { offset: [0, 4], blur: 14, spread: 0, color: egui::Color32::from_rgba_unmultiplied(0, 0, 0, shadow_alpha) })
}

fn row_label(ui: &mut egui::Ui, colors: &ThemeColors, label: &str) {
    let _ = ui.allocate_ui_with_layout(egui::vec2(LABEL_COL_W, ROW_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        let text = egui::RichText::new(label).color(rgb(colors.text)).size(13.0);
        let _ = ui.add(egui::Label::new(text).wrap_mode(egui::TextWrapMode::Extend));
    });
}

fn status_line(ui: &mut egui::Ui, colors: &ThemeColors, status: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (bar, _) = ui.allocate_exact_size(egui::vec2(3.0, 14.0), egui::Sense::hover());
        ui.painter().rect_filled(bar, egui::CornerRadius::same(2), rgb(colors.accent));
        let text = egui::RichText::new(status).color(rgb(colors.accent)).size(12.0).strong();
        let _ = ui.add(egui::Label::new(text).truncate());
    });
}

fn font_family_row(ui: &mut egui::Ui, colors: &ThemeColors, current: &str, custom: &[CustomFont], chosen: &mut Option<String>) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        row_label(ui, colors, "Font family");
        let shown = elide(family_display_name(current, custom), 26);
        let selected = egui::RichText::new(shown).color(rgb(colors.text)).size(13.0);
        egui::ComboBox::from_id_salt("ketab_text_settings_font_family")
            .selected_text(selected).width((ui.available_width() - 2.0).max(140.0))
            .show_ui(ui, |ui| {
                for (key, title) in BUILTIN_FONTS {
                    if ui.selectable_label(family_matches(current, key), title).clicked() { *chosen = Some(key.to_owned()); }
                }
                if !custom.is_empty() {
                    ui.separator();
                    for entry in custom {
                        let key = format!("custom:{}", entry.id);
                        let name = if entry.name.trim().is_empty() { "Custom font" } else { entry.name.trim() };
                        if ui.selectable_label(family_matches(current, &key), name).clicked() { *chosen = Some(key); }
                    }
                }
            });
    });
}

fn font_caption(ui: &mut egui::Ui, colors: &ThemeColors, font_label: &str, family: &str, custom: &[CustomFont]) {
    let mut label = font_label.trim();
    if label.is_empty() { label = family_display_name(family, custom); }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let prefix = egui::RichText::new("Current font:").color(rgb(secondary(colors))).size(11.5);
        let _ = ui.add(egui::Label::new(prefix).wrap_mode(egui::TextWrapMode::Extend));
        let value = egui::RichText::new(elide(label, 42)).color(rgb(colors.accent)).size(12.0).strong();
        let _ = ui.add(egui::Label::new(value).wrap_mode(egui::TextWrapMode::Extend));
    });
}

fn caption(ui: &mut egui::Ui, colors: &ThemeColors, text: &str) {
    let rich = egui::RichText::new(text).color(rgb(secondary(colors))).size(11.5);
    let _ = ui.add(egui::Label::new(rich).wrap_mode(egui::TextWrapMode::Wrap));
}

fn divider(ui: &mut egui::Ui, colors: &ThemeColors) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, egui::CornerRadius::same(0), rgb(mix_rgb(colors.card, colors.text, 0.14)));
}

#[derive(Clone, Copy)]
struct NumberSpec {
    min: f32, max: f32, slider_step: f64, slider_decimals: usize,
    drag_speed: f64, drag_decimals: usize, suffix: &'static str,
}

const SIZE_SPEC: NumberSpec = NumberSpec { min: 16.0, max: 64.0, slider_step: 0.5, slider_decimals: 1, drag_speed: 0.25, drag_decimals: 1, suffix: " pt" };
const LINE_SPEC: NumberSpec = NumberSpec { min: 1.0, max: 2.6, slider_step: 0.02, slider_decimals: 2, drag_speed: 0.01, drag_decimals: 2, suffix: "×" };
const LETTER_SPEC: NumberSpec = NumberSpec { min: -1.0, max: 4.0, slider_step: 0.1, slider_decimals: 2, drag_speed: 0.02, drag_decimals: 2, suffix: " px" };
const PARAGRAPH_SPEC: NumberSpec = NumberSpec { min: 0.0, max: 32.0, slider_step: 1.0, slider_decimals: 0, drag_speed: 0.25, drag_decimals: 1, suffix: " px" };

/// Label left, slider in the middle (value hidden) and an editable numeric
/// `DragValue` right, all aligned to the same three columns.
fn value_row(ui: &mut egui::Ui, colors: &ThemeColors, label: &str, value: &mut f32, spec: &NumberSpec) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        row_label(ui, colors, label);
        ui.spacing_mut().slider_width = (ui.available_width() - NUM_COL_W - COL_GAP).max(48.0);
        let slider = egui::Slider::new(value, spec.min..=spec.max)
            .fixed_decimals(spec.slider_decimals).step_by(spec.slider_step).suffix(spec.suffix)
            .show_value(false).clamping(egui::SliderClamping::Always);
        changed |= ui.add(slider).changed();
        let drag = egui::DragValue::new(value)
            .range(spec.min..=spec.max).speed(spec.drag_speed).suffix(spec.suffix).fixed_decimals(spec.drag_decimals);
        changed |= ui.add_sized([NUM_COL_W, ROW_H], drag).changed();
    });
    changed
}

fn fade_row(ui: &mut egui::Ui, colors: &ThemeColors, percent: &mut u8) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        row_label(ui, colors, "Fade window");
        ui.spacing_mut().slider_width = (ui.available_width() - NUM_COL_W - COL_GAP).max(48.0);
        let slider = egui::Slider::new(percent, MIN_FADE_PERCENT..=MAX_FADE_PERCENT)
            .fixed_decimals(0).suffix("%").show_value(false).clamping(egui::SliderClamping::Always);
        changed |= ui.add(slider).changed();
        let drag = egui::DragValue::new(percent)
            .range(MIN_FADE_PERCENT..=MAX_FADE_PERCENT).speed(1.0).suffix("%").fixed_decimals(0);
        changed |= ui.add_sized([NUM_COL_W, ROW_H], drag).changed();
    });
    changed
}

fn secondary_button<'a>(colors: &ThemeColors, text: &'a str) -> egui::Button<'a> {
    egui::Button::new(egui::RichText::new(text).color(rgb(colors.text)).size(12.5))
        .fill(rgb(mix_rgb(colors.card, colors.text, 0.07)))
        .stroke(egui::Stroke::new(1.0_f32, rgb(mix_rgb(colors.card, colors.text, 0.20))))
        .corner_radius(egui::CornerRadius::same(6))
}

fn primary_button<'a>(colors: &ThemeColors, text: &'a str) -> egui::Button<'a> {
    egui::Button::new(egui::RichText::new(text).color(on_accent(colors)).size(12.5).strong())
        .fill(rgb(colors.accent)).stroke(egui::Stroke::new(1.0_f32, rgb(colors.accent)))
        .corner_radius(egui::CornerRadius::same(6))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::FontSettings;
    use crate::theme::ThemePreset;

    fn font(id: &str, name: &str) -> CustomFont {
        CustomFont { id: id.to_owned(), name: name.to_owned(), file: format!("{id}.ttf") }
    }

    fn screen(width: f32, height: f32) -> egui::Rect {
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height))
    }

    fn frame(ctx: &egui::Context, screen: egui::Rect, mut run: impl FnMut(&egui::Context)) -> egui::FullOutput {
        ctx.run(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ctx| run(ctx))
    }

    fn max_vertex_alpha(ctx: &egui::Context, output: &egui::FullOutput) -> u8 {
        let mut max_alpha = 0;
        for clipped in ctx.tessellate(output.shapes.clone(), output.pixels_per_point) {
            if let egui::epaint::Primitive::Mesh(mesh) = clipped.primitive {
                for vertex in &mesh.vertices {
                    max_alpha = max_alpha.max(vertex.color.a());
                }
            }
        }
        max_alpha
    }

    fn has_rect_fill(shapes: &[egui::epaint::ClippedShape], color: egui::Color32) -> bool {
        fn inside(shape: &egui::epaint::Shape, color: egui::Color32) -> bool {
            match shape {
                egui::epaint::Shape::Rect(rect) => rect.fill == color,
                egui::epaint::Shape::Vec(shapes) => shapes.iter().any(|shape| inside(shape, color)),
                _ => false,
            }
        }
        shapes.iter().any(|clipped| inside(&clipped.shape, color))
    }

    #[test]
    fn outcome_default_is_inert() {
        let outcome = TextSettingsOutcome::default();
        assert!(!outcome.changed);
        assert!(!outcome.typography_changed);
        assert_eq!(TextSettingsUi::default().fade_percent(), 94);
    }

    #[test]
    fn every_typography_field_sets_both_flags_but_identical_drafts_do_not() {
        type Edit = fn(&mut TypographyDraft);
        type Expected = fn(&mut FontSettings);
        let cases: [(&str, Edit, Expected); 5] = [
            ("family", |d| d.family = "sans".into(), |f| f.family = "sans".into()),
            ("size", |d| d.size = 40.5, |f| f.size = 40.5),
            ("line spacing", |d| d.line_spacing = 1.80, |f| f.line_spacing = 1.80),
            ("letter spacing", |d| d.letter_spacing = 1.2, |f| f.letter_spacing = 1.2),
            ("paragraph spacing", |d| d.paragraph_spacing = 10.0, |f| f.paragraph_spacing = 10.0),
        ];
        for (name, edit, expected_edit) in cases {
            let mut settings = AppSettings::default();
            let original = settings.clone();
            let mut draft = TypographyDraft::from_settings(&settings);
            // An untouched draft is a strict no-op.
            assert_eq!(apply_changes(&mut settings, &draft), TextSettingsOutcome::default(), "{name}");
            assert_eq!(settings, original, "{name}");
            edit(&mut draft);
            let outcome = apply_changes(&mut settings, &draft);
            assert_eq!(outcome, TextSettingsOutcome { changed: true, typography_changed: true }, "{name}");
            assert_ne!(settings, original, "{name}");
            let mut expected = FontSettings::default();
            expected_edit(&mut expected);
            assert_eq!(settings.font, expected, "{name} changed the wrong fields");
            // Re-applying the same draft is a no-op: flags only report real changes.
            assert_eq!(apply_changes(&mut settings, &draft), TextSettingsOutcome::default(), "{name} repeated");
        }
        // Values that differ only by float noise are not user-visible changes.
        let mut settings = AppSettings::default();
        let mut draft = TypographyDraft::from_settings(&settings);
        draft.size += 0.000_01;
        draft.line_spacing -= 0.000_01;
        assert_eq!(apply_changes(&mut settings, &draft), TextSettingsOutcome::default());
        assert_eq!(settings, AppSettings::default());
    }

    #[test]
    fn edits_are_clamped_finite_and_families_must_be_installed() {
        let mut settings = AppSettings::default();
        settings.font.custom.push(font("vazir", "Vazirmatn"));
        let mut draft = TypographyDraft::from_settings(&settings);
        draft.family = "custom:not-installed".into();
        draft.size = 1_000.0;
        draft.line_spacing = 9.0;
        draft.letter_spacing = -5.0;
        draft.paragraph_spacing = 99.0;
        let outcome = apply_changes(&mut settings, &draft);
        assert!(outcome.changed && outcome.typography_changed);
        assert_eq!(settings.font.family, "serif", "unknown family must not be stored");
        assert_eq!(settings.font.size, 64.0);
        assert_eq!(settings.font.line_spacing, 2.6);
        assert_eq!(settings.font.letter_spacing, -1.0);
        assert_eq!(settings.font.paragraph_spacing, 32.0);
        assert_eq!(settings.font.custom, vec![font("vazir", "Vazirmatn")], "custom fonts are never dropped by an edit");

        // Non-finite widget input falls back to the default for that field.
        settings.font.size = 45.0;
        settings.font.line_spacing = 1.7;
        settings.font.letter_spacing = 1.5;
        settings.font.paragraph_spacing = 12.0;
        let mut draft = TypographyDraft::from_settings(&settings);
        draft.size = f32::NAN;
        draft.line_spacing = f32::NEG_INFINITY;
        draft.letter_spacing = 1e9;
        draft.paragraph_spacing = f32::INFINITY;
        assert!(apply_changes(&mut settings, &draft).typography_changed);
        assert_eq!(settings.font.size, DEFAULT_SIZE);
        assert_eq!(settings.font.line_spacing, DEFAULT_LINE_SPACING);
        assert_eq!(settings.font.letter_spacing, 4.0);
        assert_eq!(settings.font.paragraph_spacing, DEFAULT_PARAGRAPH_SPACING);

        // Opening the popup on malformed saved values shows safe, finite drafts
        // without rewriting anything until the user edits a control.
        let mut broken = AppSettings::default();
        broken.font.size = f32::NAN;
        broken.font.line_spacing = f32::INFINITY;
        broken.font.letter_spacing = 900.0;
        let shown = TypographyDraft::from_settings(&broken);
        assert_eq!(shown.size, DEFAULT_SIZE);
        assert_eq!(shown.line_spacing, DEFAULT_LINE_SPACING);
        assert_eq!(shown.letter_spacing, 4.0);

        // Installed custom fonts can be selected; built-ins always can.
        let mut draft = TypographyDraft::from_settings(&settings);
        draft.family = "custom:vazir".into();
        assert_eq!(apply_changes(&mut settings, &draft), TextSettingsOutcome { changed: true, typography_changed: true });
        assert_eq!(settings.font.family, "custom:vazir");
        draft.family = "mono".into();
        assert!(apply_changes(&mut settings, &draft).typography_changed);
        assert_eq!(settings.font.family, "mono");
        // Legacy bare custom ids match their canonical key and are left alone.
        settings.font.family = "vazir".into();
        let draft = TypographyDraft::from_settings(&settings);
        assert_eq!(apply_changes(&mut settings, &draft), TextSettingsOutcome::default());
        assert_eq!(settings.font.family, "vazir");
        let mut canonical = TypographyDraft::from_settings(&settings);
        canonical.family = "custom:vazir".into();
        assert_eq!(apply_changes(&mut settings, &canonical), TextSettingsOutcome::default());
        assert_eq!(settings.font.family, "vazir");
    }

    #[test]
    fn reset_restores_only_typography_defaults_and_flags_only_real_changes() {
        let mut settings = AppSettings::default();
        let original = settings.clone();
        assert_eq!(reset_typography(&mut settings), TextSettingsOutcome::default());
        assert_eq!(settings, original, "resetting defaults must not dirty settings");

        settings.theme = ThemePreset::Night;
        settings.dim_percent = 20;
        settings.scroll_speed = 2.2;
        settings.pages_per_view = 2;
        settings.library_enabled = true;
        settings.font.custom = vec![font("vazir", "Vazirmatn"), font("long", "Long Book Face")];
        settings.font.family = "custom:vazir".into();
        settings.font.size = 42.0;
        settings.font.line_spacing = 1.9;
        settings.font.letter_spacing = 0.8;
        settings.font.paragraph_spacing = 12.0;
        let mut expected = settings.clone();
        expected.font.family = "serif".into();
        expected.font.size = 30.0;
        expected.font.line_spacing = 1.42;
        expected.font.letter_spacing = 0.0;
        expected.font.paragraph_spacing = 4.0;
        let outcome = reset_typography(&mut settings);
        assert_eq!(outcome, TextSettingsOutcome { changed: true, typography_changed: true });
        assert_eq!(settings, expected, "reset must touch only typography values");
        assert_eq!(settings.font.custom.len(), 2, "custom fonts survive reset");
        assert_eq!(reset_typography(&mut settings), TextSettingsOutcome::default());
        assert_eq!(settings, expected);

        // A single changed number still flags a real reset; custom fonts stay.
        let mut settings = AppSettings::default();
        settings.font.custom = vec![font("vazir", "Vazirmatn")];
        settings.font.paragraph_spacing = 8.0;
        let outcome = reset_typography(&mut settings);
        assert_eq!(outcome, TextSettingsOutcome { changed: true, typography_changed: true });
        assert_eq!(settings.font, FontSettings { custom: vec![font("vazir", "Vazirmatn")], ..FontSettings::default() });
    }

    #[test]
    fn renders_all_presets_and_custom_fonts_inside_minimum_and_large_windows() {
        for (width, height) in [(560.0, 420.0), (900.0, 700.0)] {
            for preset in ThemePreset::ALL {
                let ctx = egui::Context::default();
                let bounds = screen(width, height);
                let mut settings = AppSettings::default();
                settings.theme = preset;
                settings.font.custom = vec![
                    font("vazir_12345678", "Vazirmatn"),
                    font("very_long", "The Extraordinarily Long Book Face Collection"),
                ];
                let family = match preset {
                    ThemePreset::Day => "serif",
                    ThemePreset::Night => "custom:vazir_12345678",
                    ThemePreset::LightSepia => "sans",
                    ThemePreset::DarkSepia => "custom:very_long",
                    ThemePreset::Custom => "custom:vazir_12345678",
                };
                settings.font.family = family.into();
                settings.font.size = 37.5;
                settings.font.line_spacing = 1.70;
                settings.font.letter_spacing = 0.6;
                settings.font.paragraph_spacing = 9.0;
                if preset == ThemePreset::Custom {
                    settings.custom_theme = ThemeColors::preset(ThemePreset::DarkSepia);
                    settings.custom_theme.accent = [206, 96, 148];
                }
                let before = settings.clone();
                let colors = settings.colors();
                let font_label = match family {
                    "serif" => "Serif",
                    "sans" => "Sans Serif",
                    "custom:very_long" => "The Extraordinarily Long Book Face Collection",
                    _ => "Vazirmatn",
                };
                let status = match preset {
                    ThemePreset::Night => Some("Text updated · 694 pages"),
                    ThemePreset::DarkSepia => Some("Text updated · 1,204 pages"),
                    ThemePreset::Custom => Some("   "),
                    _ => None,
                };
                let mut view = TextSettingsUi::new();
                let mut open = true;
                for pass in 0..5 {
                    let mut outcome = TextSettingsOutcome::default();
                    let _ = frame(&ctx, bounds, |ctx| {
                        outcome = view.show(ctx, &mut open, &mut settings, &colors, font_label, status);
                    });
                    assert!(open, "{} {width}x{height} closed itself on pass {pass}", preset.label());
                    assert_eq!(outcome, TextSettingsOutcome::default(), "{} {width}x{height} edited settings while drawing", preset.label());
                    assert_eq!(settings, before, "{} {width}x{height} mutated settings while drawing", preset.label());
                    assert_eq!(view.fade_percent(), 94);
                    // A newly shown egui window takes one sizing pass, which
                    // eframe discards, before its rect is final.
                    if pass == 0 {
                        continue;
                    }
                    let rect = ctx.memory(|m| m.area_rect(egui::Id::new("Text settings"))).expect("Text settings window remembered");
                    let tag = format!("{} {width}x{height} pass {pass}: {rect:?}", preset.label());
                    assert!(rect.width() >= 350.0 && rect.width() <= 390.0, "compact width expected: {tag}");
                    assert!(rect.height() <= 360.0, "popup too tall: {tag}");
                    assert!(rect.min.x >= -0.01 && rect.min.y >= -0.01, "off screen (top/left): {tag}");
                    assert!(rect.max.x <= bounds.max.x + 0.01 && rect.max.y <= bounds.max.y + 0.01, "off screen (bottom/right): {tag}");
                    assert!((bounds.right() - rect.right() - 14.0).abs() <= 1.0, "not anchored to the right edge: {tag}");
                    assert!(rect.top() >= EDGE_MARGIN - 0.01 && rect.top() <= ANCHOR_TOP_MAX + 0.01, "unexpected top offset: {tag}");
                    if pass == 4 {
                        eprintln!("{tag}");
                    }
                }
            }
        }
    }

    #[test]
    fn fade_is_ui_only_translucent_and_persists_across_opens() {
        let ctx = egui::Context::default();
        let bounds = screen(900.0, 700.0);
        let colors = ThemeColors::preset(ThemePreset::Night);
        let mut settings = AppSettings { theme: ThemePreset::Night, ..Default::default() };
        let before = settings.clone();
        let mut view = TextSettingsUi::new();
        assert_eq!(view.fade_percent(), 94);
        assert!((view.opacity() - 0.94).abs() < 1e-6);
        let style_before = ctx.style();
        let mut open = true;
        let render = |view: &mut TextSettingsUi, open: &mut bool, settings: &mut AppSettings| {
            let mut outcome = TextSettingsOutcome::default();
            let output = frame(&ctx, bounds, |ctx| {
                outcome = view.show(ctx, open, settings, &colors, "Serif", None);
            });
            (outcome, output)
        };

        // egui builds its font atlas on the first pass, so colours come from pass two.
        let (warm, _) = render(&mut view, &mut open, &mut settings);
        assert!(open && warm == TextSettingsOutcome::default());
        let (outcome, output) = render(&mut view, &mut open, &mut settings);
        assert!(open && outcome == TextSettingsOutcome::default() && settings == before);
        assert!(std::sync::Arc::ptr_eq(&style_before, &ctx.style()), "global egui style must be restored after drawing");
        let alpha94 = max_vertex_alpha(&ctx, &output);
        assert!(alpha94 > 0 && alpha94 < 255, "default fade must be translucent, got max alpha {alpha94}");
        assert!(has_rect_fill(&output.shapes, ThemeColors::with_alpha(colors.card, 240)), "frame background is not translucent");

        // A fade change is UI-only: no flags, no settings mutation, still open.
        view.set_fade_percent(50);
        assert_eq!(view.opacity(), 0.5);
        let (outcome, output) = render(&mut view, &mut open, &mut settings);
        assert!(open && outcome == TextSettingsOutcome::default() && settings == before);
        let alpha50 = max_vertex_alpha(&ctx, &output);
        assert!((112..=128).contains(&alpha50), "at 50% title bar, frame, controls and text must all be faded; max alpha {alpha50}");
        assert!(has_rect_fill(&output.shapes, ThemeColors::with_alpha(colors.card, 128)), "frame fill ignores fade");

        // Closing hides the popup completely (no draw calls) and keeps the chosen fade.
        let mut closed = false;
        let (outcome, output) = render(&mut view, &mut closed, &mut settings);
        assert!(!closed && outcome == TextSettingsOutcome::default() && settings == before);
        assert_eq!(view.fade_percent(), 50, "fade must persist while closed");
        assert!(output.shapes.is_empty(), "closed popup must not draw");

        // Reopening uses the persisted fade; 100% is fully opaque again.
        open = true;
        let (_, output) = render(&mut view, &mut open, &mut settings);
        assert!(open && view.fade_percent() == 50 && view.opacity() == 0.5 && max_vertex_alpha(&ctx, &output) <= 128);
        view.set_fade_percent(100);
        let (outcome, output) = render(&mut view, &mut open, &mut settings);
        assert!(outcome == TextSettingsOutcome::default() && settings == before);
        assert_eq!(max_vertex_alpha(&ctx, &output), 255, "100% fade must be opaque");
        assert!(has_rect_fill(&output.shapes, ThemeColors::with_alpha(colors.card, 255)));

        // The slider range is enforced in state; a fade-only change never flags work.
        view.set_fade_percent(1);
        assert!(view.fade_percent() == 45 && (view.opacity() - 0.45).abs() < 1e-6);
        view.set_fade_percent(200);
        assert_eq!(view.fade_percent(), 100);
        let mut untouched = AppSettings::default();
        let snapshot = untouched.clone();
        let draft = TypographyDraft::from_settings(&untouched);
        view.set_fade_percent(60);
        assert_eq!(apply_changes(&mut untouched, &draft), TextSettingsOutcome::default());
        assert!(untouched == snapshot && view.fade_percent() == 60);
    }
}
