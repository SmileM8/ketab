//! Dedicated compact "Text settings" popup for quick EPUB typography tuning.
//!
//! The popup edits `AppSettings::font` and the Flow line-width freedom in
//! place and reports what happened through
//! [`TextSettingsOutcome`]. It never saves, reflows or touches files: the
//! caller owns those side effects.
//! The window fade is UI-only state kept in [`TextSettingsUi`] and is
//! deliberately not persisted in settings.

use crate::font_download::{DownloadProgress, FontDownloads};
use crate::fonts::{
    builtin_label, format_size, is_builtin_key, is_installed, GENERIC_FONTS, OPTIONAL_FONTS,
};
use crate::settings::{
    clamp_finite, AppSettings, CustomFont, DEFAULT_FLOW_WIDTH, MAX_FLOW_WIDTH, MIN_FLOW_WIDTH,
};
use crate::theme::{luma, mix_rgb, ThemeColors};
use eframe::egui;
use std::path::Path;

const DEFAULT_FAMILY: &str = "serif";
const DEFAULT_SIZE: f32 = 30.0;
const DEFAULT_LINE_SPACING: f32 = 1.42;
const DEFAULT_LETTER_SPACING: f32 = 0.0;
const DEFAULT_PARAGRAPH_SPACING: f32 = 4.0;
const DEFAULT_FADE_PERCENT: u8 = 94;
/// Low enough to be almost invisible: 10% leaves the frame, title bar, text
/// and every control at roughly one tenth opacity, so the page behind shows
/// through clearly while the window can still be found and dragged back up.
const MIN_FADE_PERCENT: u8 = 10;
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
/// Vertical gap between rows in the normal layout.
const ITEM_SPACING_Y: f32 = 6.0;
/// Tighter row gap used only when caller chrome leaves too little height for
/// the normal layout (a 420 pt window with a 36 pt custom title bar). It keeps
/// the whole popup, including its bottom margin, on screen below that chrome.
const COMPACT_ITEM_SPACING_Y: f32 = 3.5;
/// Outer width: content + frame padding + border on both sides.
const POPUP_WIDTH: f32 = CONTENT_WIDTH + 2.0 * (12.0 + 1.0);
/// Measured egui 0.31 outer heights, rounded up, with and without a status
/// line. The Flow width row and its help caption are included: without a
/// status line the popup is ~370.7 pt tall and with one ~398.7 pt, so on the
/// 420 pt minimum-height window it slides up to keep a bottom margin.
const POPUP_HEIGHT: f32 = 372.0;
const POPUP_HEIGHT_WITH_STATUS: f32 = 400.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextSettingsOutcome {
    /// Any font setting or the Flow width changed; the caller should
    /// save settings.
    pub changed: bool,
    /// Family, size, line/letter/paragraph spacing changed; reflow the EPUB.
    /// Padding-only changes leave this false.
    pub typography_changed: bool,
}

/// Popup state that survives closing and reopening the popup: the chosen fade
/// (UI-only) plus the bookkeeping that keeps the click which opened the popup
/// from immediately dismissing it again.
pub struct TextSettingsUi {
    fade_percent: u8,
    /// `Context::cumulative_pass_nr` of the last pass in which the popup was
    /// drawn. Used to tell a brand new open from a repeated pass of the same
    /// frame or the next frame of an already-open popup.
    shown_last_pass: Option<u64>,
    /// `InputState::time` of the frame in which the popup opened. All passes
    /// of that frame share it and must not dismiss the popup; later frames
    /// have a larger time and are armed for click-outside dismissal.
    opened_at_time: Option<f64>,
    /// Whether the primary button press currently in progress began outside
    /// every surface of the popup. A dismissal is only honoured when the
    /// matching release is an actual click, so dragging a slider out of the
    /// window or starting a drag on the page keeps the popup open.
    press_started_outside: bool,
    /// Height reserved at the top of the viewport by caller-painted chrome
    /// (title bar/toolbar). Zero in fullscreen and by default.
    top_inset: f32,
    /// Set by a drop-down click on an uninstalled/downloading optional family;
    /// the app takes it after `show` and starts the download (selecting the
    /// family once it succeeds). Cleared every frame.
    download_request: Option<String>,
}

impl Default for TextSettingsUi {
    fn default() -> Self {
        Self::new()
    }
}

impl TextSettingsUi {
    pub fn new() -> Self {
        Self {
            fade_percent: DEFAULT_FADE_PERCENT,
            shown_last_pass: None,
            opened_at_time: None,
            press_started_outside: false,
            top_inset: 0.0,
            download_request: None,
        }
    }

    /// Tells the popup how much space the caller's own chrome occupies at the
    /// top of the viewport, in logical points. The popup is placed below that
    /// inset: its top is clamped to `EDGE_MARGIN + inset ..= ANCHOR_TOP_MAX + inset`
    /// and it still slides up to keep a bottom margin when there is room.
    /// Pass `0.0` in fullscreen (the default); non-finite or negative values
    /// are treated as no inset. This is placement-only state: it never edits
    /// settings, never changes the fade and never sets outcome flags.
    pub fn set_top_inset(&mut self, inset: f32) {
        self.top_inset = if inset.is_finite() && inset > 0.0 {
            inset
        } else {
            0.0
        };
    }

    /// Current window opacity, `0.10..=1.0`. Default is `0.94`.
    pub fn opacity(&self) -> f32 {
        self.fade_percent as f32 / 100.0
    }

    /// Current window opacity as a whole percentage, `10..=100`.
    #[allow(dead_code)]
    pub fn fade_percent(&self) -> u8 {
        self.fade_percent
    }

    /// Changes only the popup's transparency. Never touches settings or flags.
    #[allow(dead_code)]
    fn set_fade_percent(&mut self, percent: u8) {
        self.fade_percent = percent.clamp(MIN_FADE_PERCENT, MAX_FADE_PERCENT);
    }

    /// Take the optional-family download requested by a click in the font
    /// drop-down during the last `show`, if any. The caller starts the download
    /// and selects the family on success.
    pub fn take_download_request(&mut self) -> Option<String> {
        self.download_request.take()
    }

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
        data_dir: &Path,
        downloads: &FontDownloads,
        status: Option<&str>,
    ) -> TextSettingsOutcome {
        let mut out = TextSettingsOutcome::default();
        self.download_request = None;
        if !*open {
            self.shown_last_pass = None;
            self.opened_at_time = None;
            self.press_started_outside = false;
            return out;
        }
        // egui may run the same frame's input through several passes (a fresh
        // Window asks for a sizing pass). eframe stamps every pass of a frame
        // with the same `time`; consecutive passes are recognised through the
        // cumulative pass counter. A popup that was not drawn in the previous
        // pass starts a new open session: the press/release that opened it
        // belongs to the toolbar, not to the popup, and must not dismiss it.
        let pass_nr = ctx.cumulative_pass_nr();
        let now = ctx.input(|i| i.time);
        let continued_from_last_pass = self.shown_last_pass == Some(pass_nr.wrapping_sub(1));
        if !continued_from_last_pass {
            self.opened_at_time = Some(now);
            self.press_started_outside = false;
        }
        self.shown_last_pass = Some(pass_nr);
        let opening_frame = self.opened_at_time == Some(now);
        let fade = self.opacity().clamp(0.0, 1.0);
        let screen = ctx.screen_rect();
        let inset = self.top_inset;
        let has_status = status.is_some_and(|text| !text.trim().is_empty());
        let height = if has_status {
            POPUP_HEIGHT_WITH_STATUS
        } else {
            POPUP_HEIGHT
        };
        // Right side below the toolbar. On the 420 pt minimum-height window
        // with a status notice, slide up just enough to keep it all on screen.
        // The whole allowed range moves down by the caller's top inset so the
        // popup never covers a custom title bar/toolbar painted there.
        let top_min = EDGE_MARGIN + inset;
        let top_max = ANCHOR_TOP_MAX + inset;
        // If the inset leaves less height than the normal layout needs (the
        // minimum-size window below a 36 pt custom title bar), tighten only the
        // vertical row gap so the popup still fits between the inset and the
        // bottom margin instead of overlapping either edge.
        let available_height = screen.height() - top_min - EDGE_MARGIN;
        let compact = available_height < height;
        let top = (screen.height() - height - EDGE_MARGIN).clamp(top_min, top_max);
        // Explicit top-left: a fresh anchored Window would jump after its first pass.
        let left = (screen.right() + ANCHOR_RIGHT - POPUP_WIDTH).max(EDGE_MARGIN);

        let mut draft = TypographyDraft::from_settings(settings);
        let mut edited = false;
        let mut reset_clicked = false;
        let mut close_requested = false;
        // Set while the font-family drop-down is visible this frame. Clicks
        // inside that separate egui popup belong to the text popup.
        let mut font_popup: Option<(egui::Id, egui::LayerId)> = None;
        let mut requested_download: Option<String> = None;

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

        let window_response = egui::Window::new("Text settings")
            .open(open).fixed_pos(egui::pos2(left, top)).resizable(false).collapsible(false)
            .title_bar(true).fade_in(false)
            .frame(popup_frame(colors, fade))
            .show(ctx, |ui| {
                ctx.set_style(original_style.clone());
                ui.style_mut().visuals = original_style.visuals.clone();
                ui.set_opacity(fade);
                ui.set_width(CONTENT_WIDTH);
                let spacing = ui.spacing_mut();
                spacing.item_spacing = egui::vec2(8.0, if compact { COMPACT_ITEM_SPACING_Y } else { ITEM_SPACING_Y });
                spacing.button_padding = egui::vec2(10.0, 4.0);
                spacing.interact_size.y = ROW_H;

                if let Some(status) = status.map(str::trim).filter(|s| !s.is_empty()) {
                    status_line(ui, colors, status);
                }
                let mut chosen_family: Option<String> = None;
                font_popup = font_family_row(ui, colors, &draft.family, &settings.font.custom, data_dir, downloads, &mut chosen_family, &mut requested_download);
                if let Some(key) = chosen_family { draft.family = key; edited = true; }
                font_caption(ui, colors, font_label, &settings.font.family, &settings.font.custom);

                divider(ui, colors);
                edited |= value_row(ui, colors, "Font size", &mut draft.size, &SIZE_SPEC);
                edited |= value_row(ui, colors, "Line spacing", &mut draft.line_spacing, &LINE_SPEC);
                edited |= value_row(ui, colors, "Letter spacing", &mut draft.letter_spacing, &LETTER_SPEC);
                edited |= value_row(ui, colors, "Paragraph spacing", &mut draft.paragraph_spacing, &PARAGRAPH_SPEC);
                caption(ui, colors, "EPUB text reflows as you adjust. PDFs keep their layout.");

                divider(ui, colors);
                // Flow width is a layout-geometry setting, not typography: it
                // widens lines by thinning margins/gutters and merging parallel
                // columns up to one full-page column at 100%.
                edited |= percent_row(ui, colors, "Flow width", &mut draft.flow_width, MIN_FLOW_WIDTH, MAX_FLOW_WIDTH);
                caption(ui, colors, "Higher % = longer Flow lines, thinner margins and fewer columns; 100% = one edge-to-edge full-page column. Default 0%.");
                // Fade is bound to UI-only state and deliberately excluded from `edited`.
                let _fade_changed = percent_row(ui, colors, "Fade window", &mut self.fade_percent, MIN_FADE_PERCENT, MAX_FADE_PERCENT);

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    reset_clicked |= ui.add(secondary_button(colors, "Reset text")).clicked();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close_requested |= ui.add(primary_button(colors, "Done")).clicked();
                    });
                });
            });

        ctx.set_style(original_style);
        self.download_request = requested_download;
        if *open && !opening_frame {
            if let Some(window_layer) = window_response
                .as_ref()
                .map(|response| response.response.layer_id)
            {
                let popup_layer = font_popup.map(|(_, layer)| layer);
                // Is this position on the popup or on the font drop-down
                // that belongs to it? The drop-down is a separate egui Area
                // in the Foreground order, above the window's Middle layer.
                let owns = |pos: egui::Pos2| match ctx.layer_id_at(pos) {
                    Some(layer) => layer == window_layer || Some(layer) == popup_layer,
                    None => false,
                };
                // Remember where the primary button went down. Presses inside
                // the window (sliders, buttons, combo button, title bar) hit
                // its own layer; presses on the font drop-down hit its layer.
                let presses: Vec<egui::Pos2> = ctx.input(|i| {
                    i.events
                        .iter()
                        .filter_map(|event| match event {
                            egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed: true,
                                ..
                            } => Some(*pos),
                            _ => None,
                        })
                        .collect()
                });
                if let Some(pos) = presses.last() {
                    self.press_started_outside = !owns(*pos);
                }
                // Dismiss on the *release* of a click that started outside.
                // Waiting for the release keeps the toolbar's own toggle
                // button working: egui reports its click on release, and the
                // app toggles the popup closed before `show` runs that frame.
                // It also means a drag that merely passes or ends outside
                // (sliders, text selection, scrolling) is never mistaken for
                // a click elsewhere.
                let clicked = ctx.input(|i| i.pointer.button_clicked(egui::PointerButton::Primary));
                if self.press_started_outside && clicked {
                    self.press_started_outside = false;
                    *open = false;
                    // The drop-down lives in egui's memory; forget it too so
                    // it does not reappear the next time the popup opens.
                    if let Some((popup_id, _)) = font_popup {
                        ctx.memory_mut(|memory| {
                            if memory.is_popup_open(popup_id) {
                                memory.close_popup();
                            }
                        });
                    }
                }
            }
        }
        if close_requested {
            *open = false;
        }
        if !*open {
            self.shown_last_pass = None;
            self.opened_at_time = None;
            self.press_started_outside = false;
        }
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
    /// Flow line-width freedom, 0..=100 percent (0 = classic Flow columns).
    flow_width: u8,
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
            paragraph_spacing: clamp_finite(
                font.paragraph_spacing,
                0.0,
                32.0,
                DEFAULT_PARAGRAPH_SPACING,
            ),
            flow_width: settings.flow_width.clamp(MIN_FLOW_WIDTH, MAX_FLOW_WIDTH),
        }
    }
}

fn nearly_equal(a: f32, b: f32) -> bool {
    (a - b).abs() < EPSILON
}

/// Applies an edited draft, clamping every number and accepting only installed
/// families. Returns changed flags only for real differences. `changed` also
/// covers Flow width; `typography_changed` never does, because width changes
/// the column geometry, not the type.
fn apply_changes(settings: &mut AppSettings, draft: &TypographyDraft) -> TextSettingsOutcome {
    let mut typography_changed = false;
    let font = &mut settings.font;
    apply_number(
        &mut font.size,
        draft.size,
        16.0,
        64.0,
        DEFAULT_SIZE,
        &mut typography_changed,
    );
    apply_number(
        &mut font.line_spacing,
        draft.line_spacing,
        1.0,
        2.6,
        DEFAULT_LINE_SPACING,
        &mut typography_changed,
    );
    apply_number(
        &mut font.letter_spacing,
        draft.letter_spacing,
        -1.0,
        4.0,
        DEFAULT_LETTER_SPACING,
        &mut typography_changed,
    );
    apply_number(
        &mut font.paragraph_spacing,
        draft.paragraph_spacing,
        0.0,
        32.0,
        DEFAULT_PARAGRAPH_SPACING,
        &mut typography_changed,
    );
    // Re-selecting the current family is a no-op, including legacy bare custom
    // ids that match a `custom:<id>` key. Unknown names are ignored.
    if !family_matches(&font.family, &draft.family)
        && family_selectable(&draft.family, &font.custom)
    {
        font.family = draft.family.clone();
        typography_changed = true;
    }
    let flow_width = draft.flow_width.clamp(MIN_FLOW_WIDTH, MAX_FLOW_WIDTH);
    let width_changed = settings.flow_width != flow_width;
    if width_changed {
        settings.flow_width = flow_width;
    }
    TextSettingsOutcome {
        changed: typography_changed || width_changed,
        typography_changed,
    }
}

/// Writes a clamped, finite value only when it really differs from the saved one.
fn apply_number(
    current: &mut f32,
    edited: f32,
    lo: f32,
    hi: f32,
    fallback: f32,
    changed: &mut bool,
) {
    let value = clamp_finite(edited, lo, hi, fallback);
    if !nearly_equal(*current, value) {
        *current = value;
        *changed = true;
    }
}

/// Restores the typography defaults and the default Flow width (0%).
/// The custom font list, every other setting and the popup fade are left
/// untouched. `typography_changed` is true only when font settings changed; a
/// reset that only restores default Flow width reports `changed` alone.
fn reset_typography(settings: &mut AppSettings) -> TextSettingsOutcome {
    let font = &settings.font;
    let typography_differs = font.family != DEFAULT_FAMILY
        || !nearly_equal(font.size, DEFAULT_SIZE)
        || !nearly_equal(font.line_spacing, DEFAULT_LINE_SPACING)
        || !nearly_equal(font.letter_spacing, DEFAULT_LETTER_SPACING)
        || !nearly_equal(font.paragraph_spacing, DEFAULT_PARAGRAPH_SPACING);
    let width_differs = settings.flow_width != DEFAULT_FLOW_WIDTH;
    if !typography_differs && !width_differs {
        return TextSettingsOutcome::default();
    }
    if typography_differs {
        let font = &mut settings.font;
        font.family = DEFAULT_FAMILY.to_owned();
        font.size = DEFAULT_SIZE;
        font.line_spacing = DEFAULT_LINE_SPACING;
        font.letter_spacing = DEFAULT_LETTER_SPACING;
        font.paragraph_spacing = DEFAULT_PARAGRAPH_SPACING;
    }
    if width_differs {
        settings.flow_width = DEFAULT_FLOW_WIDTH;
    }
    TextSettingsOutcome {
        changed: true,
        typography_changed: typography_differs,
    }
}

/// Whether `stored` refers to the same font as a combo key (a generic key, a
/// optional family key or "custom:<id>"). Bare custom ids written by older
/// versions match only when they are not also the key of a built-in family.
fn family_matches(stored: &str, key: &str) -> bool {
    match key.strip_prefix("custom:") {
        Some(id) => stored == key || (stored == id && !is_builtin_key(stored)),
        None => stored == key,
    }
}

fn family_selectable(key: &str, custom: &[CustomFont]) -> bool {
    if is_builtin_key(key) {
        return true;
    }
    match key.strip_prefix("custom:") {
        Some(id) => custom.iter().any(|entry| !id.is_empty() && entry.id == id),
        None => false,
    }
}

fn selected_custom<'a>(family: &str, custom: &'a [CustomFont]) -> Option<&'a CustomFont> {
    if is_builtin_key(family) {
        return None;
    }
    let id = family.strip_prefix("custom:").unwrap_or(family);
    if id.is_empty() {
        return None;
    }
    custom.iter().find(|entry| entry.id == id)
}

fn family_display_name<'a>(family: &'a str, custom: &'a [CustomFont]) -> &'a str {
    if let Some(label) = builtin_label(family) {
        return label;
    }
    match selected_custom(family, custom) {
        Some(entry) if !entry.name.trim().is_empty() => entry.name.trim(),
        Some(_) => "Custom font",
        None => "Unavailable font",
    }
}

fn elide(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut short: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    short.push('…');
    short
}

// ---------------------------------------------------------------------------
// Theme-aware painting and compact controls
// ---------------------------------------------------------------------------

fn rgb(rgb: [u8; 3]) -> egui::Color32 {
    ThemeColors::egui_color(rgb)
}

fn secondary(colors: &ThemeColors) -> [u8; 3] {
    // Captions lean towards body text so they survive the translucent fade.
    mix_rgb(colors.muted, colors.text, 0.35)
}

fn on_accent(colors: &ThemeColors) -> egui::Color32 {
    if luma(colors.accent) > 0.58 {
        egui::Color32::from_rgb(22, 24, 28)
    } else {
        egui::Color32::from_rgb(255, 255, 255)
    }
}

/// Fades the colours egui's native title bar uses: its text through the
/// override colour and its close button through the interactive foregrounds.
fn fade_title_bar(visuals: &mut egui::Visuals, fade: f32) {
    let fade = fade.clamp(0.0, 1.0);
    let title = visuals.text_color().gamma_multiply(fade);
    visuals.override_text_color = Some(title);
    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
    ] {
        widget.fg_stroke.color = widget.fg_stroke.color.gamma_multiply(fade);
    }
}

/// Translucent, theme-aware frame. Alpha is baked into fill, border and shadow
/// so the page behind stays visible through the popup at low fade values.
/// The shadow falls off with the square of the fade: it sits underneath the
/// whole window, so fading it linearly would add a constant dark haze to a
/// nearly invisible popup (at 10% it would raise the bare background from
/// 10.2% to 13.7%). Squared, it is still present at comfortable fades but
/// contributes at most one alpha level at the minimum.
fn popup_frame(colors: &ThemeColors, fade: f32) -> egui::Frame {
    let fade = fade.clamp(0.0, 1.0);
    let alpha = (fade * 255.0).round() as u8;
    let border = mix_rgb(colors.card, colors.text, 0.20);
    let shadow_strength = if colors.is_dark() { 104.0 } else { 48.0 };
    let shadow_alpha = if fade > 0.0 {
        ((shadow_strength * fade * fade).round() as u8).max(1)
    } else {
        0
    };
    egui::Frame::new()
        .fill(ThemeColors::with_alpha(colors.card, alpha))
        .stroke(egui::Stroke::new(
            1.0_f32,
            ThemeColors::with_alpha(border, alpha),
        ))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .shadow(egui::epaint::Shadow {
            offset: [0, 4],
            blur: 14,
            spread: 0,
            color: egui::Color32::from_rgba_unmultiplied(0, 0, 0, shadow_alpha),
        })
}

fn row_label(ui: &mut egui::Ui, colors: &ThemeColors, label: &str) {
    let _ = ui.allocate_ui_with_layout(
        egui::vec2(LABEL_COL_W, ROW_H),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let text = egui::RichText::new(label)
                .color(rgb(colors.text))
                .size(13.0);
            let _ = ui.add(egui::Label::new(text).wrap_mode(egui::TextWrapMode::Extend));
        },
    );
}

fn status_line(ui: &mut egui::Ui, colors: &ThemeColors, status: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (bar, _) = ui.allocate_exact_size(egui::vec2(3.0, 14.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(bar, egui::CornerRadius::same(2), rgb(colors.accent));
        let text = egui::RichText::new(status)
            .color(rgb(colors.accent))
            .size(12.0)
            .strong();
        let _ = ui.add(egui::Label::new(text).truncate());
    });
}

/// Font family label + combo. Returns the popup id and paint layer of the
/// open drop-down while it is visible this frame, so click-outside handling
/// can tell "selecting a font" from "clicking elsewhere".
#[allow(clippy::too_many_arguments)]
fn font_family_row(
    ui: &mut egui::Ui,
    colors: &ThemeColors,
    current: &str,
    custom: &[CustomFont],
    data_dir: &Path,
    downloads: &FontDownloads,
    chosen: &mut Option<String>,
    requested_download: &mut Option<String>,
) -> Option<(egui::Id, egui::LayerId)> {
    let mut open_popup = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        row_label(ui, colors, "Font family");
        let shown = elide(family_display_name(current, custom), 26);
        let selected = egui::RichText::new(shown)
            .color(rgb(colors.text))
            .size(13.0);
        let combo = egui::ComboBox::from_id_salt("ketab_text_settings_font_family")
            .selected_text(selected)
            .width((ui.available_width() - 2.0).max(140.0))
            // Tall enough to show the generic choices and all seven optional
            // families at once; imported fonts follow below and scroll if needed.
            .height(288.0)
            .show_ui(ui, |ui| {
                for (key, title) in GENERIC_FONTS {
                    if ui
                        .selectable_label(family_matches(current, key), title)
                        .clicked()
                    {
                        *chosen = Some(key.to_owned());
                    }
                }
                ui.separator();
                menu_heading(ui, "Optional reading fonts");
                for entry in &OPTIONAL_FONTS {
                    let progress = downloads.progress(entry.key);
                    let installed = is_installed(data_dir, entry.key);
                    let (text, tip) = optional_menu_entry(entry, progress, installed);
                    let response = ui
                        .selectable_label(family_matches(current, entry.key), text)
                        .on_hover_text(tip);
                    if response.clicked() {
                        if installed && progress.is_none() {
                            *chosen = Some(entry.key.to_owned());
                        } else {
                            *requested_download = Some(entry.key.to_owned());
                        }
                    }
                }
                if !custom.is_empty() {
                    ui.separator();
                    menu_heading(ui, "Your fonts");
                    for entry in custom {
                        let key = format!("custom:{}", entry.id);
                        let name = if entry.name.trim().is_empty() {
                            "Custom font"
                        } else {
                            entry.name.trim()
                        };
                        if ui
                            .selectable_label(family_matches(current, &key), name)
                            .clicked()
                        {
                            *chosen = Some(key);
                        }
                    }
                }
            });
        if combo.inner.is_some() {
            // egui stores a ComboBox menu under `button_id.with("popup")` and
            // always paints it in the Foreground order.
            let popup_id = combo.response.id.with("popup");
            open_popup = Some((
                popup_id,
                egui::LayerId::new(egui::Order::Foreground, popup_id),
            ));
        }
    });
    open_popup
}

/// Text and hover description for an optional family in the compact drop-down.
fn optional_menu_entry(
    entry: &crate::fonts::OptionalFont,
    progress: Option<DownloadProgress>,
    installed: bool,
) -> (String, String) {
    if let Some(progress) = progress {
        (
            format!("{} — downloading… {}%", entry.label, progress.percent()),
            format!(
                "{} — {}. Downloading {} of {} ({}%). Click to use it when ready.",
                entry.label,
                entry.category,
                format_size(progress.received as usize),
                format_size(entry.download_bytes),
                progress.percent()
            ),
        )
    } else if installed {
        (
            entry.label.to_string(),
            format!(
                "{} — {}. Downloaded; works offline.",
                entry.label, entry.blurb
            ),
        )
    } else {
        (
            format!("{} — download", entry.label),
            format!(
                "Download {} ({}) — {}. Internet is needed once; it then works offline.",
                entry.label,
                format_size(entry.download_bytes),
                entry.blurb
            ),
        )
    }
}

/// Non-interactive group heading inside a font drop-down.
fn menu_heading(ui: &mut egui::Ui, text: &str) {
    let _ =
        ui.add(egui::Label::new(egui::RichText::new(text).size(11.0).strong()).selectable(false));
}

fn font_caption(
    ui: &mut egui::Ui,
    colors: &ThemeColors,
    font_label: &str,
    family: &str,
    custom: &[CustomFont],
) {
    let mut label = font_label.trim();
    if label.is_empty() {
        label = family_display_name(family, custom);
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let prefix = egui::RichText::new("Current font:")
            .color(rgb(secondary(colors)))
            .size(11.5);
        let _ = ui.add(egui::Label::new(prefix).wrap_mode(egui::TextWrapMode::Extend));
        let value = egui::RichText::new(elide(label, 42))
            .color(rgb(colors.accent))
            .size(12.0)
            .strong();
        let _ = ui.add(egui::Label::new(value).wrap_mode(egui::TextWrapMode::Extend));
    });
}

fn caption(ui: &mut egui::Ui, colors: &ThemeColors, text: &str) {
    let rich = egui::RichText::new(text)
        .color(rgb(secondary(colors)))
        .size(11.5);
    let _ = ui.add(egui::Label::new(rich).wrap_mode(egui::TextWrapMode::Wrap));
}

fn divider(ui: &mut egui::Ui, colors: &ThemeColors) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(
        rect,
        egui::CornerRadius::same(0),
        rgb(mix_rgb(colors.card, colors.text, 0.14)),
    );
}

#[derive(Clone, Copy)]
struct NumberSpec {
    min: f32,
    max: f32,
    slider_step: f64,
    slider_decimals: usize,
    drag_speed: f64,
    drag_decimals: usize,
    suffix: &'static str,
}

const SIZE_SPEC: NumberSpec = NumberSpec {
    min: 16.0,
    max: 64.0,
    slider_step: 0.5,
    slider_decimals: 1,
    drag_speed: 0.25,
    drag_decimals: 1,
    suffix: " pt",
};
const LINE_SPEC: NumberSpec = NumberSpec {
    min: 1.0,
    max: 2.6,
    slider_step: 0.02,
    slider_decimals: 2,
    drag_speed: 0.01,
    drag_decimals: 2,
    suffix: "×",
};
const LETTER_SPEC: NumberSpec = NumberSpec {
    min: -1.0,
    max: 4.0,
    slider_step: 0.1,
    slider_decimals: 2,
    drag_speed: 0.02,
    drag_decimals: 2,
    suffix: " px",
};
const PARAGRAPH_SPEC: NumberSpec = NumberSpec {
    min: 0.0,
    max: 32.0,
    slider_step: 1.0,
    slider_decimals: 0,
    drag_speed: 0.25,
    drag_decimals: 1,
    suffix: " px",
};

/// Label left, slider in the middle (value hidden) and an editable numeric
/// `DragValue` right, all aligned to the same three columns.
fn value_row(
    ui: &mut egui::Ui,
    colors: &ThemeColors,
    label: &str,
    value: &mut f32,
    spec: &NumberSpec,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        row_label(ui, colors, label);
        ui.spacing_mut().slider_width = (ui.available_width() - NUM_COL_W - COL_GAP).max(48.0);
        let slider = egui::Slider::new(value, spec.min..=spec.max)
            .fixed_decimals(spec.slider_decimals)
            .step_by(spec.slider_step)
            .suffix(spec.suffix)
            .show_value(false)
            .clamping(egui::SliderClamping::Always);
        changed |= ui.add(slider).changed();
        let drag = egui::DragValue::new(value)
            .range(spec.min..=spec.max)
            .speed(spec.drag_speed)
            .suffix(spec.suffix)
            .fixed_decimals(spec.drag_decimals);
        changed |= ui.add_sized([NUM_COL_W, ROW_H], drag).changed();
    });
    changed
}

/// Label left, whole-percent slider (value hidden) and numeric `DragValue`
/// right. Used for the UI-only window fade and the persisted Flow width.
fn percent_row(
    ui: &mut egui::Ui,
    colors: &ThemeColors,
    label: &str,
    percent: &mut u8,
    min: u8,
    max: u8,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = COL_GAP;
        row_label(ui, colors, label);
        ui.spacing_mut().slider_width = (ui.available_width() - NUM_COL_W - COL_GAP).max(48.0);
        let slider = egui::Slider::new(percent, min..=max)
            .fixed_decimals(0)
            .suffix("%")
            .show_value(false)
            .clamping(egui::SliderClamping::Always);
        changed |= ui.add(slider).changed();
        let drag = egui::DragValue::new(percent)
            .range(min..=max)
            .speed(1.0)
            .suffix("%")
            .fixed_decimals(0);
        changed |= ui.add_sized([NUM_COL_W, ROW_H], drag).changed();
    });
    changed
}

fn secondary_button<'a>(colors: &ThemeColors, text: &'a str) -> egui::Button<'a> {
    egui::Button::new(egui::RichText::new(text).color(rgb(colors.text)).size(12.5))
        .fill(rgb(mix_rgb(colors.card, colors.text, 0.07)))
        .stroke(egui::Stroke::new(
            1.0_f32,
            rgb(mix_rgb(colors.card, colors.text, 0.20)),
        ))
        .corner_radius(egui::CornerRadius::same(6))
}

fn primary_button<'a>(colors: &ThemeColors, text: &'a str) -> egui::Button<'a> {
    egui::Button::new(
        egui::RichText::new(text)
            .color(on_accent(colors))
            .size(12.5)
            .strong(),
    )
    .fill(rgb(colors.accent))
    .stroke(egui::Stroke::new(1.0_f32, rgb(colors.accent)))
    .corner_radius(egui::CornerRadius::same(6))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::FACE_ROLES;
    use crate::settings::FontSettings;
    use crate::theme::ThemePreset;

    fn font(id: &str, name: &str) -> CustomFont {
        CustomFont {
            id: id.to_owned(),
            name: name.to_owned(),
            file: format!("{id}.ttf"),
        }
    }

    fn screen(width: f32, height: f32) -> egui::Rect {
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height))
    }

    fn frame(
        ctx: &egui::Context,
        screen: egui::Rect,
        mut run: impl FnMut(&egui::Context),
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| run(ctx),
        )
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

    // -----------------------------------------------------------------------
    // Headless popup driver. Every call is one rendered frame at a distinct
    // synthetic time; `Context::run` still performs its own multi-pass layout
    // with the same time stamp, exactly like eframe.
    // -----------------------------------------------------------------------

    struct PopupHarness {
        ctx: egui::Context,
        bounds: egui::Rect,
        settings: AppSettings,
        colors: ThemeColors,
        view: TextSettingsUi,
        open: bool,
        time: f64,
        status: Option<String>,
        data_dir: std::path::PathBuf,
        downloads: FontDownloads,
    }

    struct Rendered {
        open: bool,
        outcome: TextSettingsOutcome,
        output: egui::FullOutput,
    }

    impl PopupHarness {
        fn new(preset: ThemePreset, width: f32, height: f32) -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};
            static NEXT_DIR: AtomicU32 = AtomicU32::new(0);
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(1.0);
            let settings = AppSettings {
                theme: preset,
                ..Default::default()
            };
            let colors = settings.colors();
            let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let data_dir = std::env::temp_dir()
                .join(format!("ketab-text-settings-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&data_dir);
            std::fs::create_dir_all(&data_dir).unwrap();
            Self {
                ctx,
                bounds: screen(width, height),
                settings,
                colors,
                view: TextSettingsUi::new(),
                open: false,
                time: 10.0,
                status: None,
                data_dir,
                downloads: FontDownloads::new(),
            }
        }

        fn step(&mut self, events: Vec<egui::Event>) -> Rendered {
            self.time += 1.0 / 60.0;
            let Self {
                ctx,
                bounds,
                settings,
                colors,
                view,
                open,
                time,
                status,
                data_dir,
                downloads,
            } = self;
            let mut outcome = TextSettingsOutcome::default();
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(*bounds),
                    time: Some(*time),
                    predicted_dt: 1.0 / 60.0,
                    events,
                    ..Default::default()
                },
                |ctx| {
                    outcome = view.show(
                        ctx,
                        open,
                        settings,
                        colors,
                        "Serif",
                        data_dir,
                        downloads,
                        status.as_deref(),
                    )
                },
            );
            Rendered {
                open: *open,
                outcome,
                output,
            }
        }

        /// Install repository fixture bytes as a downloaded optional family.
        fn install_fixture(&self, key: &str) {
            install_fixture(&self.data_dir, key);
        }

        /// A few idle frames so sizes and hover state have settled.
        fn settle(&mut self) -> Rendered {
            let mut last = self.step(vec![]);
            for _ in 0..3 {
                last = self.step(vec![]);
            }
            last
        }

        fn rect(&self) -> egui::Rect {
            self.ctx
                .memory(|memory| memory.area_rect(egui::Id::new("Text settings")))
                .expect("Text settings window remembered")
        }

        fn move_to(&mut self, pos: egui::Pos2) -> Rendered {
            self.step(vec![egui::Event::PointerMoved(pos)])
        }
        fn press(&mut self, pos: egui::Pos2) -> Rendered {
            self.step(vec![primary(pos, true)])
        }
        fn release(&mut self, pos: egui::Pos2) -> Rendered {
            self.step(vec![primary(pos, false)])
        }

        /// Press and release in separate frames, like a normal human click.
        fn click(&mut self, pos: egui::Pos2) -> Rendered {
            let _ = self.move_to(pos);
            let _ = self.press(pos);
            self.release(pos)
        }
    }

    impl Drop for PopupHarness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.data_dir);
        }
    }

    fn install_fixture(data_dir: &Path, key: &str) {
        let assets: Vec<Vec<u8>> = OPTIONAL_FONTS
            .iter()
            .find(|entry| entry.key == key)
            .map(|_| {
                FACE_ROLES
                    .iter()
                    .map(|role| {
                        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                            .join(format!("assets/fonts/{key}/{role}.deflate"));
                        std::fs::read(&path)
                            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
                    })
                    .collect()
            })
            .expect("known fixture family");
        crate::fonts::store_optional_family(data_dir, key, &assets).expect("fixture installs");
    }

    fn primary(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        }
    }

    fn text_rects(output: &egui::FullOutput, wanted: &str) -> Vec<egui::Rect> {
        fn walk(shape: &egui::epaint::Shape, wanted: &str, out: &mut Vec<egui::Rect>) {
            match shape {
                egui::epaint::Shape::Text(text) => {
                    if text.galley.text() == wanted {
                        out.push(egui::Rect::from_min_size(text.pos, text.galley.size()));
                    }
                }
                egui::epaint::Shape::Vec(shapes) => {
                    shapes.iter().for_each(|shape| walk(shape, wanted, out))
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &output.shapes {
            walk(&clipped.shape, wanted, &mut out);
        }
        out
    }

    fn painted_text(output: &egui::FullOutput) -> String {
        fn walk(shape: &egui::epaint::Shape, out: &mut String) {
            match shape {
                egui::epaint::Shape::Text(text) => {
                    out.push_str(text.galley.text());
                    out.push('\n');
                }
                egui::epaint::Shape::Vec(shapes) => {
                    shapes.iter().for_each(|shape| walk(shape, out))
                }
                _ => {}
            }
        }
        let mut out = String::new();
        for clipped in &output.shapes {
            walk(&clipped.shape, &mut out);
        }
        out
    }

    fn center_of(output: &egui::FullOutput, text: &str) -> egui::Pos2 {
        text_rects(output, text)
            .first()
            .unwrap_or_else(|| panic!("{text:?} was not painted"))
            .center()
    }

    // -----------------------------------------------------------------------
    // Tiny software rasterizer for the actual tessellated egui output.
    //
    // It follows what the glow backend does for this popup: sample epaint's
    // premultiplied vertex colours (and the font atlas coverage for glyph
    // triangles), clip each primitive, then source-over blend in paint order
    // into a transparent premultiplied RGBA canvas. Starting transparent makes
    // the canvas alpha the popup's effective opacity at every pixel.
    // -----------------------------------------------------------------------

    struct Rasterized {
        width: usize,
        height: usize,
        /// Premultiplied sRGB values in 0..=1, row-major.
        pixels: Vec<[f32; 4]>,
    }

    impl Rasterized {
        fn at(&self, x: usize, y: usize) -> [f32; 4] {
            self.pixels[y * self.width + x]
        }

        /// Composite the popup pixels over an opaque page colour (sRGB, 0..255).
        fn over(&self, x: usize, y: usize, page: [u8; 3]) -> [u8; 3] {
            let src = self.at(x, y);
            let mut out = [0u8; 3];
            for channel in 0..3 {
                let behind = page[channel] as f32 / 255.0;
                out[channel] = ((src[channel] + behind * (1.0 - src[3])).clamp(0.0, 1.0) * 255.0)
                    .round() as u8;
            }
            out
        }
    }

    fn sample_font_coverage(coverage: &[f32], size: [usize; 2], u: f32, v: f32) -> f32 {
        let (w, h) = (size[0], size[1]);
        let x = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let y = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (tx, ty) = (x - x0 as f32, y - y0 as f32);
        let texel = |ix: usize, iy: usize| coverage[iy * w + ix];
        let top = texel(x0, y0) * (1.0 - tx) + texel(x1, y0) * tx;
        let bottom = texel(x0, y1) * (1.0 - tx) + texel(x1, y1) * tx;
        top * (1.0 - ty) + bottom * ty
    }

    fn rasterize_output(
        ctx: &egui::Context,
        output: &egui::FullOutput,
        region: egui::Rect,
    ) -> Rasterized {
        assert!(
            (output.pixels_per_point - 1.0).abs() < 1e-6,
            "rasterizer assumes one sample per logical point"
        );
        let font = ctx.fonts(|fonts| fonts.image());
        let font_coverage: Vec<f32> = font
            .srgba_pixels(None)
            .map(|pixel| pixel.a() as f32 / 255.0)
            .collect();
        assert_eq!(font_coverage.len(), font.size[0] * font.size[1]);
        let width = region.width().ceil() as usize;
        let height = region.height().ceil() as usize;
        let mut pixels = vec![[0.0f32; 4]; width * height];

        for clipped in ctx.tessellate(output.shapes.clone(), output.pixels_per_point) {
            let clip = clipped.clip_rect.intersect(region);
            if clip.width() <= 0.0 || clip.height() <= 0.0 {
                continue;
            }
            let egui::epaint::Primitive::Mesh(mesh) = &clipped.primitive else {
                continue;
            };
            for triangle in mesh.indices.chunks_exact(3) {
                let [v0, v1, v2] = [
                    &mesh.vertices[triangle[0] as usize],
                    &mesh.vertices[triangle[1] as usize],
                    &mesh.vertices[triangle[2] as usize],
                ];
                let (a, b, c) = (v0.pos, v1.pos, v2.pos);
                let area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
                if area.abs() < 1e-9 {
                    continue;
                }
                let min_x = a.x.min(b.x).min(c.x).max(clip.left()).max(region.left());
                let max_x = a.x.max(b.x).max(c.x).min(clip.right()).min(region.right());
                let min_y = a.y.min(b.y).min(c.y).max(clip.top()).max(region.top());
                let max_y =
                    a.y.max(b.y)
                        .max(c.y)
                        .min(clip.bottom())
                        .min(region.bottom());
                if max_x < min_x || max_y < min_y {
                    continue;
                }
                let px0 = ((min_x - region.left()).floor().max(0.0)) as usize;
                let px1 = (((max_x - region.left()).ceil()) as usize).min(width);
                let py0 = ((min_y - region.top()).floor().max(0.0)) as usize;
                let py1 = (((max_y - region.top()).ceil()) as usize).min(height);
                let color = |vertex: &egui::epaint::Vertex| {
                    let rgba = vertex.color.to_array();
                    [
                        rgba[0] as f32 / 255.0,
                        rgba[1] as f32 / 255.0,
                        rgba[2] as f32 / 255.0,
                        rgba[3] as f32 / 255.0,
                    ]
                };
                let (c0, c1, c2) = (color(v0), color(v1), color(v2));
                let solid = v0.uv == egui::epaint::WHITE_UV
                    && v1.uv == egui::epaint::WHITE_UV
                    && v2.uv == egui::epaint::WHITE_UV;
                for py in py0..py1 {
                    // The sub-pixel offset keeps sampled centres off shared
                    // triangle edges, so the two halves of a quad never both
                    // claim the same pixel.
                    let y = region.top() + py as f32 + 0.5 + 0.000_37;
                    for px in px0..px1 {
                        let x = region.left() + px as f32 + 0.5 + 0.000_53;
                        if x < clip.left()
                            || x > clip.right()
                            || y < clip.top()
                            || y > clip.bottom()
                        {
                            continue;
                        }
                        let w0 = ((b.y - c.y) * (x - c.x) + (c.x - b.x) * (y - c.y)) / area;
                        let w1 = ((c.y - a.y) * (x - c.x) + (a.x - c.x) * (y - c.y)) / area;
                        let w2 = 1.0 - w0 - w1;
                        if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                            continue;
                        }
                        let coverage = if solid {
                            1.0
                        } else {
                            let u = v0.uv.x * w0 + v1.uv.x * w1 + v2.uv.x * w2;
                            let v = v0.uv.y * w0 + v1.uv.y * w1 + v2.uv.y * w2;
                            sample_font_coverage(&font_coverage, font.size, u, v)
                        };
                        let mut src = [0.0f32; 4];
                        for channel in 0..4 {
                            src[channel] =
                                (c0[channel] * w0 + c1[channel] * w1 + c2[channel] * w2) * coverage;
                        }
                        let dst = &mut pixels[py * width + px];
                        let keep = 1.0 - src[3];
                        for channel in 0..4 {
                            dst[channel] = src[channel] + dst[channel] * keep;
                        }
                    }
                }
            }
        }
        Rasterized {
            width,
            height,
            pixels,
        }
    }

    #[test]
    fn outcome_default_is_inert() {
        let outcome = TextSettingsOutcome::default();
        assert!(!outcome.changed);
        assert!(!outcome.typography_changed);
        assert_eq!(TextSettingsUi::default().fade_percent(), 94);
        assert_eq!(DEFAULT_FADE_PERCENT, 94);
        assert_eq!(
            MIN_FADE_PERCENT, 10,
            "the fade must be able to go almost invisible"
        );
        assert_eq!(MAX_FADE_PERCENT, 100);
    }

    #[test]
    fn every_typography_field_sets_both_flags_but_identical_drafts_do_not() {
        type Edit = fn(&mut TypographyDraft);
        type Expected = fn(&mut FontSettings);
        let cases: [(&str, Edit, Expected); 5] = [
            (
                "family",
                |d| d.family = "sans".into(),
                |f| f.family = "sans".into(),
            ),
            ("size", |d| d.size = 40.5, |f| f.size = 40.5),
            (
                "line spacing",
                |d| d.line_spacing = 1.80,
                |f| f.line_spacing = 1.80,
            ),
            (
                "letter spacing",
                |d| d.letter_spacing = 1.2,
                |f| f.letter_spacing = 1.2,
            ),
            (
                "paragraph spacing",
                |d| d.paragraph_spacing = 10.0,
                |f| f.paragraph_spacing = 10.0,
            ),
        ];
        for (name, edit, expected_edit) in cases {
            let mut settings = AppSettings::default();
            let original = settings.clone();
            let mut draft = TypographyDraft::from_settings(&settings);
            // An untouched draft is a strict no-op.
            assert_eq!(
                apply_changes(&mut settings, &draft),
                TextSettingsOutcome::default(),
                "{name}"
            );
            assert_eq!(settings, original, "{name}");
            edit(&mut draft);
            let outcome = apply_changes(&mut settings, &draft);
            assert_eq!(
                outcome,
                TextSettingsOutcome {
                    changed: true,
                    typography_changed: true
                },
                "{name}"
            );
            assert_ne!(settings, original, "{name}");
            let mut expected = FontSettings::default();
            expected_edit(&mut expected);
            assert_eq!(settings.font, expected, "{name} changed the wrong fields");
            // Re-applying the same draft is a no-op: flags only report real changes.
            assert_eq!(
                apply_changes(&mut settings, &draft),
                TextSettingsOutcome::default(),
                "{name} repeated"
            );
        }
        // Values that differ only by float noise are not user-visible changes.
        let mut settings = AppSettings::default();
        let mut draft = TypographyDraft::from_settings(&settings);
        draft.size += 0.000_01;
        draft.line_spacing -= 0.000_01;
        assert_eq!(
            apply_changes(&mut settings, &draft),
            TextSettingsOutcome::default()
        );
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
        assert_eq!(
            settings.font.family, "serif",
            "unknown family must not be stored"
        );
        assert_eq!(settings.font.size, 64.0);
        assert_eq!(settings.font.line_spacing, 2.6);
        assert_eq!(settings.font.letter_spacing, -1.0);
        assert_eq!(settings.font.paragraph_spacing, 32.0);
        assert_eq!(
            settings.font.custom,
            vec![font("vazir", "Vazirmatn")],
            "custom fonts are never dropped by an edit"
        );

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
        assert_eq!(
            apply_changes(&mut settings, &draft),
            TextSettingsOutcome {
                changed: true,
                typography_changed: true
            }
        );
        assert_eq!(settings.font.family, "custom:vazir");
        draft.family = "mono".into();
        assert!(apply_changes(&mut settings, &draft).typography_changed);
        assert_eq!(settings.font.family, "mono");
        // Legacy bare custom ids match their canonical key and are left alone.
        settings.font.family = "vazir".into();
        let draft = TypographyDraft::from_settings(&settings);
        assert_eq!(
            apply_changes(&mut settings, &draft),
            TextSettingsOutcome::default()
        );
        assert_eq!(settings.font.family, "vazir");
        let mut canonical = TypographyDraft::from_settings(&settings);
        canonical.family = "custom:vazir".into();
        assert_eq!(
            apply_changes(&mut settings, &canonical),
            TextSettingsOutcome::default()
        );
        assert_eq!(settings.font.family, "vazir");

        // Every generic and optional reading family is selectable out of the box
        // and displays its catalogue label.
        for (key, label) in crate::fonts::BUILTIN_FONTS {
            assert!(
                family_selectable(key, &[]),
                "{key} must be selectable without custom fonts"
            );
            assert_eq!(family_display_name(key, &[]), label);
            assert!(selected_custom(key, &settings.font.custom).is_none());
            let mut draft = TypographyDraft::from_settings(&settings);
            draft.family = key.into();
            assert_eq!(
                apply_changes(&mut settings, &draft),
                TextSettingsOutcome {
                    changed: true,
                    typography_changed: true
                }
            );
            assert_eq!(settings.font.family, key);
        }
        // An optional key is never confused with a custom font that shares its id;
        // only the "custom:" spelling selects the imported face.
        let colliding = vec![font("lora", "My Imported Lora")];
        assert!(family_selectable("lora", &colliding));
        assert!(family_selectable("custom:lora", &colliding));
        assert!(!family_selectable("custom:lora", &[]));
        assert_eq!(family_display_name("lora", &colliding), "Lora");
        assert_eq!(
            family_display_name("custom:lora", &colliding),
            "My Imported Lora"
        );
        assert!(selected_custom("lora", &colliding).is_none());
        assert_eq!(
            selected_custom("custom:lora", &colliding).map(|entry| entry.name.as_str()),
            Some("My Imported Lora")
        );
        assert!(family_matches("lora", "lora"));
        assert!(!family_matches("custom:lora", "lora"));
        assert!(family_matches("custom:lora", "custom:lora"));
        assert!(
            !family_matches("lora", "custom:lora"),
            "a built-in key must not match a colliding custom entry"
        );
        settings.font.custom = colliding;
        settings.font.family = "serif".into();
        let mut draft = TypographyDraft::from_settings(&settings);
        draft.family = "lora".into();
        assert!(apply_changes(&mut settings, &draft).typography_changed);
        assert_eq!(settings.font.family, "lora");
        draft.family = "custom:lora".into();
        assert!(apply_changes(&mut settings, &draft).typography_changed);
        assert_eq!(settings.font.family, "custom:lora");
        draft.family = "lora".into();
        assert!(apply_changes(&mut settings, &draft).typography_changed);
        assert_eq!(settings.font.family, "lora");
    }

    #[test]
    fn reset_restores_only_typography_defaults_and_flags_only_real_changes() {
        let mut settings = AppSettings::default();
        let original = settings.clone();
        assert_eq!(
            reset_typography(&mut settings),
            TextSettingsOutcome::default()
        );
        assert_eq!(
            settings, original,
            "resetting defaults must not dirty settings"
        );

        settings.theme = ThemePreset::Night;
        settings.dim_percent = 20;
        settings.scroll_speed = 2.2;
        settings.pages_per_view = 2;
        settings.flow_columns = 3;
        settings.flow_width = 35;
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
        expected.flow_width = DEFAULT_FLOW_WIDTH;
        let outcome = reset_typography(&mut settings);
        assert_eq!(
            outcome,
            TextSettingsOutcome {
                changed: true,
                typography_changed: true
            }
        );
        assert_eq!(
            settings, expected,
            "reset must touch only typography values and Flow width"
        );
        assert_eq!(settings.font.custom.len(), 2, "custom fonts survive reset");
        assert_eq!(
            settings.flow_columns, 3,
            "other Flow settings survive reset"
        );
        assert_eq!(
            reset_typography(&mut settings),
            TextSettingsOutcome::default()
        );
        assert_eq!(settings, expected);

        // A single changed number still flags a real reset; custom fonts stay.
        let mut settings = AppSettings::default();
        settings.font.custom = vec![font("vazir", "Vazirmatn")];
        settings.font.paragraph_spacing = 8.0;
        let outcome = reset_typography(&mut settings);
        assert_eq!(
            outcome,
            TextSettingsOutcome {
                changed: true,
                typography_changed: true
            }
        );
        assert_eq!(
            settings.font,
            FontSettings {
                custom: vec![font("vazir", "Vazirmatn")],
                ..FontSettings::default()
            }
        );

        // Width alone: reset restores 0% but does not claim typography
        // changed, so the caller reflows Flow geometry instead of all pages.
        let mut width_only = AppSettings {
            theme: ThemePreset::LightSepia,
            flow_width: 20,
            ..Default::default()
        };
        let font_before = width_only.font.clone();
        let outcome = reset_typography(&mut width_only);
        assert_eq!(
            outcome,
            TextSettingsOutcome {
                changed: true,
                typography_changed: false
            }
        );
        assert_eq!(width_only.flow_width, 0);
        assert_eq!(
            width_only.font, font_before,
            "default typography is untouched by a width-only reset"
        );
        assert_eq!(
            reset_typography(&mut width_only),
            TextSettingsOutcome::default()
        );
        assert_eq!(width_only.flow_width, 0);
    }

    #[test]
    fn flow_width_edits_are_clamped_persisted_in_settings_and_never_typography() {
        // Defaults and round trips through every in-range value.
        assert_eq!(AppSettings::default().flow_width, 0);
        for percent in [0u8, 1, 50, 99, 100] {
            let mut settings = AppSettings {
                flow_width: percent,
                ..Default::default()
            };
            let draft = TypographyDraft::from_settings(&settings);
            assert_eq!(
                draft.flow_width, percent,
                "stored width must be shown as-is"
            );
            assert_eq!(
                apply_changes(&mut settings, &draft),
                TextSettingsOutcome::default(),
                "untouched {percent}%"
            );
            assert_eq!(settings.flow_width, percent);
        }

        // A width-only edit is persisted work but not typography work.
        let mut settings = AppSettings::default();
        let original = settings.clone();
        let mut draft = TypographyDraft::from_settings(&settings);
        draft.flow_width = 25;
        let outcome = apply_changes(&mut settings, &draft);
        assert_eq!(
            outcome,
            TextSettingsOutcome {
                changed: true,
                typography_changed: false
            }
        );
        assert_eq!(settings.flow_width, 25);
        assert_eq!(
            settings.font, original.font,
            "width must not alter font settings"
        );
        assert_eq!(settings.theme, original.theme);
        assert_eq!(
            apply_changes(&mut settings, &draft),
            TextSettingsOutcome::default(),
            "same width again is inert"
        );
        let reopened = TypographyDraft::from_settings(&settings);
        assert_eq!(
            reopened.flow_width, 25,
            "the popup reopens with the stored width"
        );
        assert_eq!(
            apply_changes(&mut settings, &reopened),
            TextSettingsOutcome::default(),
            "reopening without edits changes nothing"
        );

        // Editing width together with typography reports both kinds of work.
        let mut mixed = AppSettings::default();
        let mut draft = TypographyDraft::from_settings(&mixed);
        draft.flow_width = 100;
        draft.size = 40.0;
        assert_eq!(
            apply_changes(&mut mixed, &draft),
            TextSettingsOutcome {
                changed: true,
                typography_changed: true
            }
        );
        assert_eq!((mixed.flow_width, mixed.font.size), (100, 40.0));

        // A typography-only edit keeps the stored width.
        let mut typo = AppSettings {
            flow_width: 60,
            ..Default::default()
        };
        let mut draft = TypographyDraft::from_settings(&typo);
        draft.line_spacing = 1.9;
        assert_eq!(
            apply_changes(&mut typo, &draft),
            TextSettingsOutcome {
                changed: true,
                typography_changed: true
            }
        );
        assert_eq!((typo.flow_width, typo.font.line_spacing), (60, 1.9));

        // Malformed in-memory values display safely and are normalised on edit.
        let broken = AppSettings {
            flow_width: 250,
            ..Default::default()
        };
        assert_eq!(TypographyDraft::from_settings(&broken).flow_width, 100);
        let mut fresh = AppSettings {
            flow_width: 55,
            ..Default::default()
        };
        let mut out_of_range = TypographyDraft::from_settings(&fresh);
        out_of_range.flow_width = u8::MAX;
        assert_eq!(
            apply_changes(&mut fresh, &out_of_range),
            TextSettingsOutcome {
                changed: true,
                typography_changed: false
            }
        );
        assert_eq!(fresh.flow_width, 100);
        // Width survives a real settings save/load round trip.
        let path = std::env::temp_dir().join(format!(
            "ketab-text-settings-width-{}/settings.json",
            std::process::id()
        ));
        let saved = AppSettings {
            flow_width: 33,
            ..settings
        };
        saved.save_to(&path).unwrap();
        assert_eq!(AppSettings::load_from(&path), saved);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn opening_toolbar_click_never_dismisses_the_popup() {
        let toolbar = egui::pos2(760.0, 40.0);
        let outside = egui::pos2(40.0, 650.0);

        // The usual human click: press in one frame, release in the next. The
        // toolbar toggles `open` on release, so the popup is first drawn on
        // the very frame that carries the release.
        let mut h = PopupHarness::new(ThemePreset::Night, 900.0, 700.0);
        let idle = h.step(vec![]);
        assert!(
            !idle.open && idle.output.shapes.is_empty(),
            "closed popup must not paint"
        );
        let _ = h.move_to(toolbar);
        let down = h.press(toolbar);
        assert!(
            !down.open && down.output.shapes.is_empty(),
            "still closed while only the toolbar press arrived"
        );
        h.open = true;
        let up = h.release(toolbar);
        assert!(
            up.open,
            "the release that opens the popup must not be treated as a click outside"
        );
        assert_eq!(up.outcome, TextSettingsOutcome::default());
        let settled = h.settle();
        assert!(
            settled.open,
            "popup must stay open on the following idle frames"
        );
        let rect = h.rect();
        assert!(
            !rect.contains(toolbar) && !rect.contains(outside),
            "test points must lie outside the popup: {rect:?}"
        );

        // Close with Done and reopen on the very next frame with a coalesced
        // press+release (both pointer events delivered in one frame).
        let done = center_of(&settled.output, "Done");
        let closed = h.click(done);
        assert!(!closed.open, "Done must close");
        h.open = true;
        let coalesced = h.step(vec![
            egui::Event::PointerMoved(toolbar),
            primary(toolbar, true),
            primary(toolbar, false),
        ]);
        assert!(
            coalesced.open,
            "press+release in the frame that opens the popup is still the opening click"
        );
        let settled = h.settle();
        assert!(
            settled.open,
            "coalesced opening click must leave the popup open"
        );

        // The guard is only for the opening frame: the next click elsewhere
        // on a later frame dismisses the popup (again with both events together).
        let away = h.step(vec![
            egui::Event::PointerMoved(outside),
            primary(outside, true),
            primary(outside, false),
        ]);
        assert!(
            !away.open,
            "a fresh click outside on a later frame must dismiss the popup"
        );
        assert_eq!(away.outcome, TextSettingsOutcome::default());
        assert_eq!(
            h.settings,
            AppSettings {
                theme: ThemePreset::Night,
                ..Default::default()
            },
            "dismissing must not edit settings"
        );
    }

    #[test]
    fn clicking_the_toolbar_toggle_while_open_closes_instead_of_reopening() {
        // The toolbar toggles `open` on the click (release) before `show` is
        // called for that frame. The popup must not already have closed itself
        // on the earlier press, or the release would toggle it back on.
        let toolbar = egui::pos2(760.0, 40.0);
        let mut h = PopupHarness::new(ThemePreset::Day, 900.0, 700.0);
        h.open = true;
        let _ = h.step(vec![]);
        let settled = h.settle();
        assert!(settled.open);
        let rect = h.rect();
        assert!(!rect.contains(toolbar));
        let hovered = h.move_to(toolbar);
        assert!(hovered.open, "hovering the toolbar button must not dismiss");
        let down = h.press(toolbar);
        assert!(down.open, "the press alone must leave the popup open so the toolbar's release-click can toggle it");
        // Frame of release: the toolbar handler flips `open` to false first.
        h.open = !h.open;
        assert!(!h.open);
        let up = h.step(vec![primary(toolbar, false)]);
        assert!(
            !up.open,
            "the toolbar toggle must close the popup, not see it reopened"
        );
        assert!(
            up.output.shapes.is_empty(),
            "nothing may be painted on the closing toggle frame"
        );
        let idle = h.step(vec![]);
        assert!(!idle.open && idle.output.shapes.is_empty());
        // The next full click on the same toolbar button opens it again.
        let down = h.press(toolbar);
        assert!(
            !down.open && down.output.shapes.is_empty(),
            "still closed during the next opening press"
        );
        h.open = !h.open;
        let up = h.step(vec![primary(toolbar, false)]);
        assert!(up.open, "the next toolbar click opens the popup normally");
        let settled = h.settle();
        assert!(
            settled.open,
            "opening from the toolbar must not be dismissed by its own click"
        );
    }

    #[test]
    fn inside_clicks_and_slider_drags_keep_popup_open_while_outside_press_closes_it() {
        let mut h = PopupHarness::new(ThemePreset::Night, 900.0, 700.0);
        h.open = true;
        let first = h.step(vec![]);
        assert!(first.open);
        let settled = h.settle();
        assert!(settled.open);
        let rect = h.rect();
        let text = painted_text(&settled.output);
        let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            text.contains("Flow width"),
            "width row label missing from painted popup"
        );
        assert!(
            flat.contains("Higher % = longer Flow lines"),
            "width help must explain wider Flow lines: {flat}"
        );
        assert!(
            flat.contains("one edge-to-edge full-page column"),
            "width help must explain full-page lines at maximum: {flat}"
        );
        assert!(
            flat.contains("Default 0%"),
            "help must state the default: {flat}"
        );
        assert!(text.contains("Fade window"), "fade row missing");
        let font_before = h.settings.font.clone();

        // A click on a plain label inside the window never dismisses it.
        let label = center_of(&settled.output, "Font size");
        assert!(rect.contains(label));
        let inside = h.click(label);
        assert!(inside.open, "clicking inside the popup must not close it");
        assert_eq!(inside.outcome, TextSettingsOutcome::default());
        assert_eq!(h.settings.font, font_before);

        // Click the middle of the Flow width slider. Its row has the
        // same fixed geometry as the other percent rows: label 120, gap 6,
        // slider 148 (344 - 120 - 6 - 64 - 6), gap 6, numeric field 64.
        let width_label = center_of(&inside.output, "Flow width");
        let content_left = rect.left() + 13.0;
        let slider_width = CONTENT_WIDTH - LABEL_COL_W - COL_GAP - NUM_COL_W - COL_GAP;
        let slider_pos = egui::pos2(
            content_left + LABEL_COL_W + COL_GAP + slider_width * 0.5,
            width_label.y,
        );
        assert!(rect.contains(slider_pos));
        let _ = h.move_to(slider_pos);
        let down = h.press(slider_pos);
        assert!(
            down.open,
            "pressing a slider inside the popup must not dismiss it"
        );
        let up = h.release(slider_pos);
        assert!(
            up.open,
            "releasing a slider inside the popup must not dismiss it"
        );
        let slider_outcome = if down.outcome.changed {
            down.outcome
        } else {
            up.outcome
        };
        assert_eq!(
            slider_outcome,
            TextSettingsOutcome {
                changed: true,
                typography_changed: false
            },
            "Flow width slider must persist geometry work without claiming typography changed"
        );
        let mid_width = h.settings.flow_width;
        assert!(
            (25..=75).contains(&mid_width),
            "clicking the slider midpoint should set a middle percentage, got {mid_width}"
        );
        assert_eq!(
            h.settings.font, font_before,
            "width slider must not touch font settings"
        );

        // Reset text restores the default width, stays open, reports only
        // geometry work, and leaves the UI-only fade alone.
        h.view.set_fade_percent(35);
        let reset = h.click(center_of(&up.output, "Reset text"));
        assert!(reset.open, "Reset text must not dismiss the popup");
        assert_eq!(
            reset.outcome,
            TextSettingsOutcome {
                changed: true,
                typography_changed: false
            }
        );
        assert_eq!(h.settings.flow_width, 0);
        assert_eq!(
            h.settings.font, font_before,
            "Reset text must not invent typography changes when only width differed"
        );
        assert_eq!(
            h.view.fade_percent(),
            35,
            "Reset text must leave the UI-only fade untouched"
        );

        // Drag the same slider from its midpoint far outside the window to
        // the right and release there. The press began on the slider, so
        // leaving the window must not dismiss it, and the far right is 100%.
        let _ = h.move_to(slider_pos);
        let grabbed = h.press(slider_pos);
        assert!(grabbed.open);
        let outside = egui::pos2(
            (rect.right() + 80.0).min(888.0),
            (rect.bottom() + 80.0).min(690.0),
        );
        assert!(!rect.contains(outside));
        let dragged = h.step(vec![egui::Event::PointerMoved(outside)]);
        assert!(
            dragged.open,
            "dragging a slider beyond the popup is not a click outside"
        );
        assert_eq!(
            dragged.outcome,
            TextSettingsOutcome {
                changed: true,
                typography_changed: false
            },
            "dragging to the far right should change only Flow width: {dragged:?}",
            dragged = dragged.outcome
        );
        assert_eq!(
            h.settings.flow_width, 100,
            "dragging the width slider past the right edge should reach the 100% maximum"
        );
        let dropped = h.release(outside);
        assert!(
            dropped.open,
            "releasing a slider drag outside the popup must not dismiss it"
        );
        assert_eq!(h.settings.font, font_before);

        // Reset text from maximum width restores the default again.
        let reset = h.click(center_of(&dropped.output, "Reset text"));
        assert!(reset.open, "Reset text must not dismiss the popup");
        assert_eq!(
            reset.outcome,
            TextSettingsOutcome {
                changed: true,
                typography_changed: false
            }
        );
        assert_eq!(h.settings.flow_width, 0);
        assert_eq!(
            h.settings.font, font_before,
            "Reset text must not invent typography changes when only width differed"
        );
        assert_eq!(
            h.view.fade_percent(),
            35,
            "Reset text must leave the UI-only fade untouched"
        );

        // Done closes and leaves the chosen fade intact for the next open.
        let done = h.click(center_of(&reset.output, "Done"));
        assert!(!done.open, "Done must close the popup");
        assert_eq!(done.outcome, TextSettingsOutcome::default());
        assert_eq!(h.view.fade_percent(), 35);
        let closed = h.step(vec![]);
        assert!(
            !closed.open && closed.output.shapes.is_empty(),
            "closed popup must paint nothing and stay closed"
        );

        // Reopen: the persisted fade and default width come back. Hovering
        // and a half-finished press do nothing; the outside click closes on
        // its release.
        h.open = true;
        let reopened = h.step(vec![]);
        assert!(reopened.open);
        let settled = h.settle();
        assert!(
            settled.open && h.view.fade_percent() == 35 && (h.view.opacity() - 0.35).abs() < 1e-6
        );
        assert_eq!(h.settings.flow_width, 0);
        let outside = egui::pos2(rect.left() - 80.0, rect.top() + 120.0);
        let hovered = h.move_to(outside);
        assert!(hovered.open, "hovering outside must not dismiss the popup");
        let pressed = h.press(outside);
        assert!(
            pressed.open,
            "a press outside only arms the dismissal; the click completes on release"
        );
        assert_eq!(pressed.outcome, TextSettingsOutcome::default());
        assert_eq!(h.settings.flow_width, 0);
        assert_eq!(h.settings.font, font_before);
        let released = h.release(outside);
        assert!(
            !released.open,
            "releasing the primary click outside the popup must close it"
        );
        let closed = h.step(vec![]);
        assert!(
            !closed.open && closed.output.shapes.is_empty(),
            "closed popup must not keep painting after the outside click"
        );
        assert_eq!(
            h.view.fade_percent(),
            35,
            "closing by clicking outside keeps the UI-only fade"
        );

        // A press on the page that turns into a drag is not a click: the
        // popup must stay open. (Scrolling or selecting text behind it works.)
        h.open = true;
        let _ = h.step(vec![]);
        let settled = h.settle();
        assert!(settled.open);
        let _ = h.move_to(outside);
        let pressed = h.press(outside);
        assert!(pressed.open);
        let dragged = h.step(vec![egui::Event::PointerMoved(
            outside + egui::vec2(40.0, 30.0),
        )]);
        assert!(
            dragged.open,
            "moving with the button held outside must not dismiss"
        );
        let released = h.release(outside + egui::vec2(40.0, 30.0));
        assert!(
            released.open,
            "a press-drag-release on the page is not a click and must not dismiss the popup"
        );
        // A clean click afterwards still closes it.
        let clicked = h.click(outside);
        assert!(
            !clicked.open,
            "a clean click outside after the drag must dismiss the popup"
        );
    }

    #[test]
    fn font_dropdown_selection_stays_open_and_outside_press_closes_menu_and_popup() {
        let mut h = PopupHarness::new(ThemePreset::Night, 900.0, 700.0);
        h.open = true;
        let _ = h.step(vec![]);
        let settled = h.settle();
        assert!(settled.open);
        let before = h.settings.clone();

        // Open the Font family drop-down by clicking its button.
        let combo_pos = center_of(&settled.output, "Serif");
        let opened = h.click(combo_pos);
        assert!(
            opened.open && opened.outcome == TextSettingsOutcome::default(),
            "opening the font menu is not a font change or a dismiss"
        );
        let menu = h.step(vec![]);
        assert!(menu.open);
        assert!(
            h.ctx.memory(|memory| memory.any_popup_open()),
            "font drop-down should be open"
        );
        let item_pos = center_of(&menu.output, "Monospace");
        let _ = h.move_to(item_pos);
        let down = h.press(item_pos);
        assert!(down.open, "pressing an item in the font drop-down must not dismiss the text popup: item at {item_pos:?}, popup {rect:?}", rect = h.rect());
        assert_eq!(h.settings, before, "a press alone selects nothing yet");
        let up = h.release(item_pos);
        assert!(
            up.open,
            "selecting from the font drop-down must keep the text popup open"
        );
        assert_eq!(
            up.outcome,
            TextSettingsOutcome {
                changed: true,
                typography_changed: true
            }
        );
        assert_eq!(h.settings.font.family, "mono");
        let after = h.settle();
        assert!(after.open, "popup remains open after choosing a font");
        assert!(
            !h.ctx.memory(|memory| memory.any_popup_open()),
            "egui closes the font menu after selection"
        );
        assert!(
            text_rects(&after.output, "Monospace").len() >= 1,
            "the selected family is shown in the combo"
        );

        // Open the menu again, then press the page far away: both the text
        // popup and egui's dangling popup state must be dismissed.
        let combo_pos = center_of(&after.output, "Monospace");
        let _ = h.click(combo_pos);
        let menu = h.step(vec![]);
        assert!(menu.open && h.ctx.memory(|memory| memory.any_popup_open()));
        let _item_pos = center_of(&menu.output, "Sans Serif");
        let outside = egui::pos2(40.0, 650.0);
        assert!(!h.rect().contains(outside));
        let _ = h.move_to(outside);
        let pressed = h.press(outside);
        assert!(
            pressed.open,
            "the press alone has not completed the outside click yet"
        );
        assert!(
            h.ctx.memory(|memory| memory.any_popup_open()),
            "the font menu stays until the click completes or the window closes"
        );
        let released = h.release(outside);
        assert!(
            !released.open,
            "releasing the outside click must dismiss the popup"
        );
        assert!(
            !h.ctx.memory(|memory| memory.any_popup_open()),
            "the font drop-down state must be cleared together with the window"
        );
        let closed = h.step(vec![]);
        assert!(
            !closed.open && closed.output.shapes.is_empty(),
            "no lingering window or font menu may be painted after dismissal"
        );
        assert_eq!(
            h.settings.font.family, "mono",
            "dismissing must not select anything"
        );

        h.open = true;
        let reopened = h.step(vec![]);
        assert!(reopened.open);
        let settled = h.settle();
        assert!(settled.open);
        assert!(
            !h.ctx.memory(|memory| memory.any_popup_open()),
            "reopening the text popup must not resurrect the old font menu"
        );
        assert!(
            text_rects(&settled.output, "Sans Serif").is_empty(),
            "drop-down items must not be painted after reopening"
        );
    }

    #[test]
    fn font_dropdown_offers_optional_fonts_with_download_and_progress_states() {
        let mut h = PopupHarness::new(ThemePreset::Day, 900.0, 700.0);
        h.open = true;
        let _ = h.step(vec![]);
        let settled = h.settle();
        let before = h.settings.clone();
        // Open the Font family drop-down from the selected generic family.
        let opened = h.click(center_of(&settled.output, "Serif"));
        assert!(opened.open && opened.outcome == TextSettingsOutcome::default());
        let menu = h.step(vec![]);
        assert!(menu.open);
        let painted = painted_text(&menu.output);
        // Generic families stay first, followed by the optional group heading
        // and every not-yet-downloaded family clearly marked as a download.
        for wanted in [
            "Serif",
            "Sans Serif",
            "Monospace",
            "Optional reading fonts",
            "Lora — download",
            "Literata — download",
            "EB Garamond — download",
            "Merriweather — download",
            "Inter — download",
            "Open Sans — download",
            "Atkinson Hyperlegible — download",
        ] {
            assert!(
                text_rects(&menu.output, wanted).len() >= 1,
                "{wanted:?} should be painted in the open menu:\n{painted}"
            );
        }
        assert!(
            !painted.contains("Bundled reading fonts"),
            "the menu must not claim fonts are bundled in the executable"
        );
        // Clicking an uninstalled family requests a download and does not
        // change the current font or settings before the install succeeds.
        let lora_download = center_of(&menu.output, "Lora — download");
        let picked = h.click(lora_download);
        assert!(
            picked.open,
            "requesting a download must not dismiss the text popup"
        );
        assert_eq!(
            picked.outcome,
            TextSettingsOutcome::default(),
            "a download request is not a typography edit"
        );
        assert_eq!(
            h.settings, before,
            "settings stay intact until the download succeeds"
        );
        assert_eq!(h.view.take_download_request().as_deref(), Some("lora"));
        assert_eq!(
            h.view.take_download_request(),
            None,
            "the request is delivered once"
        );
        let after = h.settle();
        assert!(after.open);
        assert!(
            !h.ctx.memory(|memory| memory.any_popup_open()),
            "the drop-down closes after a request"
        );
        assert!(
            text_rects(&after.output, "Lora — download").is_empty(),
            "drop-down items are not painted once closed"
        );

        // While a family is downloading, its row reports progress and clicking
        // it still requests that it be selected as soon as it is ready.
        h.downloads.debug_set_progress("literata", 25, 100);
        let combo = center_of(&after.output, "Serif");
        let _ = h.click(combo);
        let menu = h.step(vec![]);
        let painted = painted_text(&menu.output);
        assert!(
            text_rects(&menu.output, "Literata — downloading… 25%").len() >= 1,
            "progress row should be painted:\n{painted}"
        );
        let literata_progress = center_of(&menu.output, "Literata — downloading… 25%");
        let picked = h.click(literata_progress);
        assert!(picked.open && picked.outcome == TextSettingsOutcome::default());
        assert_eq!(h.view.take_download_request().as_deref(), Some("literata"));
        assert_eq!(h.settings, before);
        let after = h.settle();

        // An installed family is listed by its plain name and selects normally.
        h.install_fixture("lora");
        let combo = center_of(&after.output, "Serif");
        let _ = h.click(combo);
        let menu = h.step(vec![]);
        let painted = painted_text(&menu.output);
        assert!(
            text_rects(&menu.output, "Lora").len() >= 1,
            "installed Lora should lose its download suffix:\n{painted}"
        );
        assert!(text_rects(&menu.output, "Lora — download").is_empty());
        let lora = center_of(&menu.output, "Lora");
        let picked = h.click(lora);
        assert!(
            picked.open,
            "choosing a downloaded optional font keeps the text popup open"
        );
        assert_eq!(
            picked.outcome,
            TextSettingsOutcome {
                changed: true,
                typography_changed: true
            }
        );
        assert_eq!(h.settings.font.family, "lora");
        assert_eq!(
            h.view.take_download_request(),
            None,
            "selecting an installed family needs no download"
        );
        let after = h.settle();
        assert!(after.open);
        assert!(!h.ctx.memory(|memory| memory.any_popup_open()));
        assert!(
            text_rects(&after.output, "Lora").len() >= 1,
            "the selected downloaded family is shown in the compact combo"
        );
        assert!(
            text_rects(&after.output, "Optional reading fonts").is_empty(),
            "drop-down items are not painted once closed"
        );
    }

    #[test]
    fn renders_all_presets_and_custom_fonts_inside_minimum_and_large_windows() {
        let downloads = FontDownloads::new();
        let data_dir = std::env::temp_dir().join("ketab-text-settings-render-no-fonts");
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
                        outcome = view.show(
                            ctx,
                            &mut open,
                            &mut settings,
                            &colors,
                            font_label,
                            &data_dir,
                            &downloads,
                            status,
                        );
                    });
                    assert!(
                        open,
                        "{} {width}x{height} closed itself on pass {pass}",
                        preset.label()
                    );
                    assert_eq!(
                        outcome,
                        TextSettingsOutcome::default(),
                        "{} {width}x{height} edited settings while drawing",
                        preset.label()
                    );
                    assert_eq!(
                        settings,
                        before,
                        "{} {width}x{height} mutated settings while drawing",
                        preset.label()
                    );
                    assert_eq!(view.fade_percent(), 94);
                    // A newly shown egui window takes one sizing pass, which
                    // eframe discards, before its rect is final.
                    if pass == 0 {
                        continue;
                    }
                    let rect = ctx
                        .memory(|m| m.area_rect(egui::Id::new("Text settings")))
                        .expect("Text settings window remembered");
                    let tag = format!("{} {width}x{height} pass {pass}: {rect:?}", preset.label());
                    assert!(
                        rect.width() >= 350.0 && rect.width() <= 390.0,
                        "compact width expected: {tag}"
                    );
                    assert!(
                        rect.height() <= POPUP_HEIGHT_WITH_STATUS + 0.01,
                        "popup too tall for the measured budget: {tag}"
                    );
                    assert!(
                        rect.min.x >= -0.01 && rect.min.y >= -0.01,
                        "off screen (top/left): {tag}"
                    );
                    assert!(
                        rect.max.x <= bounds.max.x + 0.01 && rect.max.y <= bounds.max.y + 0.01,
                        "off screen (bottom/right): {tag}"
                    );
                    assert!(
                        (bounds.right() - rect.right() - 14.0).abs() <= 1.0,
                        "not anchored to the right edge: {tag}"
                    );
                    assert!(
                        rect.top() >= EDGE_MARGIN - 0.01 && rect.top() <= ANCHOR_TOP_MAX + 0.01,
                        "unexpected top offset: {tag}"
                    );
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
        let mut settings = AppSettings {
            theme: ThemePreset::Night,
            ..Default::default()
        };
        let before = settings.clone();
        let mut view = TextSettingsUi::new();
        assert_eq!(view.fade_percent(), 94);
        assert!((view.opacity() - 0.94).abs() < 1e-6);
        let style_before = ctx.style();
        let mut open = true;
        let downloads = FontDownloads::new();
        let data_dir = std::env::temp_dir().join("ketab-text-settings-fade-no-fonts");
        let render = |view: &mut TextSettingsUi, open: &mut bool, settings: &mut AppSettings| {
            let mut outcome = TextSettingsOutcome::default();
            let output = frame(&ctx, bounds, |ctx| {
                outcome = view.show(
                    ctx, open, settings, &colors, "Serif", &data_dir, &downloads, None,
                );
            });
            (outcome, output)
        };

        // egui builds its font atlas on the first pass, so colours come from pass two.
        let (warm, _) = render(&mut view, &mut open, &mut settings);
        assert!(open && warm == TextSettingsOutcome::default());
        let (outcome, output) = render(&mut view, &mut open, &mut settings);
        assert!(open && outcome == TextSettingsOutcome::default() && settings == before);
        assert!(
            std::sync::Arc::ptr_eq(&style_before, &ctx.style()),
            "global egui style must be restored after drawing"
        );
        let alpha94 = max_vertex_alpha(&ctx, &output);
        assert!(
            alpha94 > 0 && alpha94 < 255,
            "default fade must be translucent, got max alpha {alpha94}"
        );
        assert!(
            has_rect_fill(&output.shapes, ThemeColors::with_alpha(colors.card, 240)),
            "frame background is not translucent"
        );

        // A fade change is UI-only: no flags, no settings mutation, still open.
        view.set_fade_percent(50);
        assert_eq!(view.opacity(), 0.5);
        let (outcome, output) = render(&mut view, &mut open, &mut settings);
        assert!(open && outcome == TextSettingsOutcome::default() && settings == before);
        let alpha50 = max_vertex_alpha(&ctx, &output);
        assert!(
            (112..=128).contains(&alpha50),
            "at 50% title bar, frame, controls and text must all be faded; max alpha {alpha50}"
        );
        assert!(
            has_rect_fill(&output.shapes, ThemeColors::with_alpha(colors.card, 128)),
            "frame fill ignores fade"
        );

        // Closing hides the popup completely (no draw calls) and keeps the chosen fade.
        let mut closed = false;
        let (outcome, output) = render(&mut view, &mut closed, &mut settings);
        assert!(!closed && outcome == TextSettingsOutcome::default() && settings == before);
        assert_eq!(view.fade_percent(), 50, "fade must persist while closed");
        assert!(output.shapes.is_empty(), "closed popup must not draw");

        // Reopening uses the persisted fade; 100% is fully opaque again.
        open = true;
        let (_, output) = render(&mut view, &mut open, &mut settings);
        assert!(
            open && view.fade_percent() == 50
                && view.opacity() == 0.5
                && max_vertex_alpha(&ctx, &output) <= 128
        );
        view.set_fade_percent(100);
        let (outcome, output) = render(&mut view, &mut open, &mut settings);
        assert!(outcome == TextSettingsOutcome::default() && settings == before);
        assert_eq!(
            max_vertex_alpha(&ctx, &output),
            255,
            "100% fade must be opaque"
        );
        assert!(has_rect_fill(
            &output.shapes,
            ThemeColors::with_alpha(colors.card, 255)
        ));

        // The slider range is enforced in state; a fade-only change never flags work.
        view.set_fade_percent(1);
        assert_eq!(
            view.fade_percent(),
            10,
            "the lowest fade is 10%, nearly invisible"
        );
        assert!((view.opacity() - 0.10).abs() < 1e-6);
        let (outcome, output) = render(&mut view, &mut open, &mut settings);
        assert!(open && outcome == TextSettingsOutcome::default() && settings == before);
        let alpha10 = max_vertex_alpha(&ctx, &output);
        assert!(
            (24..=26).contains(&alpha10),
            "at 10% every vertex must carry at most ~10% alpha, got max {alpha10}/255"
        );
        assert!(
            has_rect_fill(&output.shapes, ThemeColors::with_alpha(colors.card, 26)),
            "frame fill at minimum fade must be ~10% opaque"
        );
        view.set_fade_percent(200);
        assert_eq!(view.fade_percent(), 100);
        let mut untouched = AppSettings::default();
        let snapshot = untouched.clone();
        let draft = TypographyDraft::from_settings(&untouched);
        view.set_fade_percent(60);
        assert_eq!(
            apply_changes(&mut untouched, &draft),
            TextSettingsOutcome::default()
        );
        assert!(untouched == snapshot && view.fade_percent() == 60);
    }

    #[test]
    fn rendered_fade_is_genuinely_translucent_from_default_down_to_ten_percent() {
        let mut h = PopupHarness::new(ThemePreset::Night, 900.0, 700.0);
        h.open = true;
        let first = h.step(vec![]);
        assert!(first.open);
        let _ = h.settle();
        let rect = h.rect();
        let colors = h.colors;
        let paper_bg = [246, 235, 211];
        let night_bg = [10, 12, 16];

        let mut measurements = Vec::new();
        for fade in [94u8, 50, 10] {
            h.view.set_fade_percent(fade);
            let rendered = h.step(vec![]);
            assert!(rendered.open && rendered.outcome == TextSettingsOutcome::default());
            let bg_alpha = (fade as f32 / 100.0 * 255.0).round() as u8;
            let frame_at_fade = popup_frame(&colors, fade as f32 / 100.0);
            let frame_alpha = bg_alpha as f32 / 255.0;
            let shadow_alpha = frame_at_fade.shadow.color.a() as f32 / 255.0;
            // The shadow is painted beneath the whole window, so a bare
            // background pixel is the translucent frame over the translucent
            // shadow. It must stay a small, genuinely fading component.
            let bare_alpha = frame_alpha + shadow_alpha * (1.0 - frame_alpha);
            assert!(shadow_alpha > 0.0 && shadow_alpha < frame_alpha, "fade {fade}%: shadow must be present but lighter than the frame, got {shadow_alpha}");
            assert!(
                shadow_alpha * 255.0
                    <= match fade {
                        94 => 92.0,
                        50 => 26.0,
                        _ => 1.0,
                    } + 0.001,
                "fade {fade}%: shadow should fall off faster than the frame, got {shadow_alpha}"
            );

            // 1. Every vertex of every primitive (frame, title text, close X,
            //    stroke, controls, glyph quads) carries at most the fade alpha.
            let vertex_alpha = max_vertex_alpha(&h.ctx, &rendered.output);
            assert_eq!(
                vertex_alpha, bg_alpha,
                "fade {fade}%: an opaque or differently faded primitive is still being painted"
            );
            assert!(
                has_rect_fill(
                    &rendered.output.shapes,
                    ThemeColors::with_alpha(colors.card, bg_alpha)
                ),
                "fade {fade}%: frame fill must carry the fade alpha"
            );

            // 2. Composite the real tessellated output over a transparent
            //    canvas and inspect the interior pixels.
            let canvas = rasterize_output(&h.ctx, &rendered.output, rect);
            let margin = 5usize;
            let (mut min, mut max, mut sum, mut count) = (1.0f32, 0.0f32, 0.0f32, 0usize);
            let (mut at_min, mut at_max) = ((margin, margin), (margin, margin));
            let mut background_only = 0usize;
            for y in margin..canvas.height - margin {
                for x in margin..canvas.width - margin {
                    let alpha = canvas.at(x, y)[3];
                    if alpha < min {
                        min = alpha;
                        at_min = (x, y);
                    }
                    if alpha > max {
                        max = alpha;
                        at_max = (x, y);
                    }
                    sum += alpha;
                    count += 1;
                    if alpha <= bare_alpha + 0.001 {
                        background_only += 1;
                    }
                }
            }
            let mean = sum / count as f32;
            let over_paper = canvas.over(at_min.0, at_min.1, paper_bg);
            let over_night = canvas.over(at_min.0, at_min.1, night_bg);
            let over_max = canvas.over(at_max.0, at_max.1, paper_bg);
            eprintln!(
                "fade {fade:>3}%: frame fill alpha {:.4} ({:.1}/255), shadow alpha {:.4} ({:.1}/255), bare background alpha {:.4} ({:.1}/255); rasterized interior min {:.4} at ({},{}), mean {:.4}, max {:.4} at ({},{}); {:.1}% of interior pixels are bare background; bare pixel over warm paper -> {over_paper:?}, over night ink -> {over_night:?}; densest pixel over warm paper -> {over_max:?}",
                frame_alpha, bg_alpha as f32, shadow_alpha, shadow_alpha * 255.0, bare_alpha, bare_alpha * 255.0,
                min, at_min.0, at_min.1, mean, max, at_max.0, at_max.1, background_only as f32 * 100.0 / count as f32,
            );
            measurements.push((fade, bare_alpha, min, mean, max, over_paper, over_night));
        }

        // Hover and pressed control states use the same painter opacity: while
        // the window sits at the minimum fade, hovering and holding a button
        // must not introduce a brighter or opaque primitive.
        let idle10 = h.step(vec![]);
        let reset_pos = center_of(&idle10.output, "Reset text");
        let hovered = h.move_to(reset_pos);
        assert!(hovered.open);
        assert_eq!(
            max_vertex_alpha(&h.ctx, &hovered.output),
            26,
            "hovered button visuals must stay at the 10% alpha budget"
        );
        let held = h.press(reset_pos);
        assert!(held.open);
        assert_eq!(
            max_vertex_alpha(&h.ctx, &held.output),
            26,
            "pressed/active button visuals must stay at the 10% alpha budget"
        );
        let released = h.release(reset_pos);
        assert!(
            released.open,
            "releasing Reset text inside the popup must not dismiss it"
        );
        assert_eq!(
            released.outcome,
            TextSettingsOutcome::default(),
            "Reset text at defaults is a no-op"
        );

        let (_, bare10, min10, mean10, max10, paper10, night10) = measurements[2];
        // Frame fill alone is 26/255 = 10.2% opaque: the minimum interior pixel
        // is the bare frame + one level of shadow, about 10.5% opaque.
        assert!(
            (bare10 - (26.0 + (1.0 - 26.0 / 255.0)) / 255.0).abs() < 0.0005,
            "expected ~10.55% bare background, got {bare10}"
        );
        assert!(
            (min10 - bare10).abs() < 0.004,
            "measured bare background {min10} should match the expected frame-over-shadow {bare10}"
        );
        assert!(min10 >= (26.0 / 255.0) - 0.0005, "no interior pixel may be more transparent than the frame fill itself, measured {min10}");
        assert!(
            mean10 < 0.16,
            "average popup opacity at minimum fade must be faint, measured {mean10}"
        );
        // Stacked layers (button fill + label over the frame) add a little
        // opacity on top of the 10.2% frame, but no layer may be opaque.
        assert!(
            max10 < 0.40,
            "densest pixel at minimum fade must still be clearly transparent, measured {max10}"
        );
        assert!(
            max10 > min10 + 0.02,
            "controls should remain faintly discernible above the bare frame"
        );

        // 3. What the user actually sees: the same bare-frame pixel over two
        //    very different pages stays close to the page colour and the two
        //    results remain clearly different, i.e. the page shows through.
        let page_share = 1.0 - min10;
        assert!(page_share > 0.89, "at minimum fade the page behind must contribute ~90% of a background pixel, got {:.1}%", page_share * 100.0);
        for channel in 0..3 {
            assert!(
                (paper10[channel] as i32 - paper_bg[channel] as i32).abs() <= 30,
                "card over warm paper should barely tint it: {paper10:?}"
            );
            assert!(
                (night10[channel] as i32 - night_bg[channel] as i32).abs() <= 30,
                "card over night ink should barely tint it: {night10:?}"
            );
        }
        let separation = |a: [u8; 3], b: [u8; 3]| {
            a.iter()
                .zip(b)
                .map(|(x, y)| (*x as i32 - y as i32).abs())
                .max()
                .unwrap_or(0)
        };
        assert!(
            separation(paper10, night10) > 150,
            "two different pages must remain clearly distinguishable through the faded popup"
        );

        let (_, bare94, min94, _, max94, _, _) = measurements[0];
        assert!(
            bare94 > 0.96 && bare94 < 0.965,
            "default fade bare background should be ~96.2% opaque, got {bare94}"
        );
        assert!(
            min94 > 240.0 / 255.0 && min94 < bare94 + 0.001,
            "default fade interior must sit between frame and bare background, measured {min94}"
        );
        assert!(max94 > 0.99, "default fade should remain comfortably readable (densest pixels near opaque), measured {max94}");
        let (_, bare50, min50, _, max50, _, _) = measurements[1];
        assert!(
            min50 > 128.0 / 255.0 && min50 < bare50 + 0.001,
            "50% fade interior must sit between frame and bare background, measured {min50}"
        );
        assert!(
            max50 > min50 && max50 < 0.95,
            "50% fade should sit between the default and minimum, measured max {max50}"
        );
    }

    #[test]
    fn top_inset_places_popup_below_custom_chrome_and_still_fits_the_viewport() {
        // Setter is defensive and placement-only state.
        let mut probe = TextSettingsUi::new();
        assert_eq!(probe.top_inset, 0.0, "default is no inset");
        probe.set_top_inset(36.0);
        assert_eq!(probe.top_inset, 36.0);
        assert_eq!(probe.fade_percent(), 94);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -20.0] {
            probe.set_top_inset(bad);
            assert_eq!(
                probe.top_inset, 0.0,
                "invalid inset {bad} must fall back to none"
            );
            probe.set_top_inset(36.0);
        }
        probe.set_top_inset(0.0);
        assert_eq!(probe.top_inset, 0.0);

        // Real egui layout across fullscreen (0), a 36 pt custom title bar,
        // the minimum 560x420 window, roomy windows and an in-between size,
        // with and without a status line and with light/dark themes.
        let cases = [
            (560.0, 420.0, 0.0, "fullscreen at minimum size"),
            (
                560.0,
                420.0,
                36.0,
                "windowed minimum size below custom title bar",
            ),
            (900.0, 700.0, 0.0, "fullscreen default"),
            (
                900.0,
                700.0,
                36.0,
                "windowed default below custom title bar",
            ),
            (640.0, 520.0, 36.0, "intermediate windowed size"),
            (
                560.0,
                452.0,
                36.0,
                "smallest height where normal spacing fits a status line",
            ),
        ];
        for (width, height, inset, label) in cases {
            for preset in [ThemePreset::Day, ThemePreset::Night] {
                for status in [None, Some("Text updated · 1,204 pages")] {
                    let mut h = PopupHarness::new(preset, width, height);
                    h.view.set_top_inset(inset);
                    h.status = status.map(str::to_owned);
                    h.open = true;
                    let first = h.step(vec![]);
                    assert!(first.open && first.outcome == TextSettingsOutcome::default());
                    for _ in 0..4 {
                        let drawn = h.step(vec![]);
                        assert!(drawn.open && drawn.outcome == TextSettingsOutcome::default());
                    }
                    assert_eq!(
                        h.settings,
                        AppSettings {
                            theme: preset,
                            ..Default::default()
                        },
                        "{label}: placement must not edit settings"
                    );
                    let rect = h.rect();
                    let tag = format!(
                        "{label} ({width}x{height}, inset {inset}, {}, status {}): {rect:?}",
                        preset.label(),
                        status.is_some()
                    );
                    assert!(
                        (rect.width() - POPUP_WIDTH).abs() <= 0.6,
                        "width must stay compact: {tag}"
                    );
                    assert!(
                        rect.top() >= EDGE_MARGIN + inset - 0.01,
                        "popup overlaps caller chrome: {tag}"
                    );
                    assert!(
                        rect.top() <= ANCHOR_TOP_MAX + inset + 0.01,
                        "popup is lower than the allowed anchor band: {tag}"
                    );
                    assert!(rect.left() >= EDGE_MARGIN - 0.01, "off screen left: {tag}");
                    assert!(
                        rect.right() <= width - EDGE_MARGIN + 0.01,
                        "off screen right: {tag}"
                    );
                    assert!(
                        rect.bottom() <= height - EDGE_MARGIN + 0.01,
                        "popup bottom must keep its margin: {tag}"
                    );
                    assert!(
                        rect.height() <= POPUP_HEIGHT_WITH_STATUS + 0.01,
                        "popup taller than its measured budget: {tag}"
                    );
                    if status.is_some() && preset == ThemePreset::Night {
                        eprintln!("{tag} height {:.1}", rect.height());
                    }

                    // Toggling between fullscreen and windowed placement moves
                    // the popup without disturbing the open state or fade.
                    h.view.set_fade_percent(60);
                    h.view.set_top_inset(0.0);
                    let full = h.step(vec![]);
                    assert!(
                        full.open && h.view.fade_percent() == 60,
                        "changing inset is placement-only: {tag}"
                    );
                    let full_rect = h.rect();
                    assert!(
                        full_rect.top() >= EDGE_MARGIN - 0.01
                            && full_rect.top() <= ANCHOR_TOP_MAX + 0.01,
                        "zero inset must restore fullscreen placement: {tag} -> {full_rect:?}"
                    );
                    assert!(
                        full_rect.bottom() <= height - EDGE_MARGIN + 0.01,
                        "fullscreen still keeps bottom margin: {tag}"
                    );
                }
            }
        }

        // On a roomy screen the inset simply moves the anchored popup down by
        // the title-bar height; on the minimum window it moves the top to the
        // inset margin while compact spacing keeps the bottom margin.
        let top_for = |width: f32, height: f32, inset: f32, status: Option<&str>| {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(1.0);
            let colors = ThemeColors::preset(ThemePreset::Night);
            let mut settings = AppSettings {
                theme: ThemePreset::Night,
                ..Default::default()
            };
            let mut view = TextSettingsUi::new();
            let downloads = FontDownloads::new();
            let data_dir = std::env::temp_dir().join("ketab-text-settings-inset-no-fonts");
            view.set_top_inset(inset);
            let mut open = true;
            for _ in 0..5 {
                let _ = frame(&ctx, screen(width, height), |ctx| {
                    let _ = view.show(
                        ctx,
                        &mut open,
                        &mut settings,
                        &colors,
                        "Serif",
                        &data_dir,
                        &downloads,
                        status,
                    );
                });
            }
            assert!(open);
            ctx.memory(|memory| memory.area_rect(egui::Id::new("Text settings")))
                .expect("popup remembered")
        };
        let large_full = top_for(900.0, 700.0, 0.0, None);
        let large_windowed = top_for(900.0, 700.0, 36.0, None);
        assert!(
            (large_full.top() - ANCHOR_TOP_MAX).abs() <= 0.01,
            "fullscreen large window anchors at the top band: {large_full:?}"
        );
        assert!(
            (large_windowed.top() - (ANCHOR_TOP_MAX + 36.0)).abs() <= 0.01,
            "custom title bar shifts the anchor down: {large_windowed:?}"
        );
        assert!((large_windowed.top() - large_full.top() - 36.0).abs() <= 0.01);
        let small_full_status = top_for(560.0, 420.0, 0.0, Some("Text updated"));
        let small_windowed_status = top_for(560.0, 420.0, 36.0, Some("Text updated"));
        assert!(
            small_full_status.top() < ANCHOR_TOP_MAX,
            "minimum height slides the status layout up: {small_full_status:?}"
        );
        assert!(
            small_windowed_status.top() >= EDGE_MARGIN + 36.0 - 0.01,
            "windowed minimum clears the title bar: {small_windowed_status:?}"
        );
        assert!(
            small_windowed_status.bottom() <= 420.0 - EDGE_MARGIN + 0.01,
            "windowed minimum keeps bottom margin: {small_windowed_status:?}"
        );
        assert!(small_windowed_status.height() < small_full_status.height() - 20.0, "compact spacing only shrinks the constrained layout: windowed {small_windowed_status:?}, fullscreen {small_full_status:?}");
    }
}
