//! Self-contained Settings window for Ketab.
//!
//! The UI edits `AppSettings` in place and reports what happened through
//! [`PrefsOutcome`]. It never saves, opens dialogs, imports fonts or touches
//! files; the caller owns those side effects.

use crate::font_download::{DownloadProgress, FontDownloads};
use crate::fonts::{
    builtin_label, format_size, is_builtin_key, is_installed, optional, GENERIC_FONTS,
    OPTIONAL_FONTS,
};
use crate::settings::{AppSettings, CustomFont, PerformanceMode};
use crate::theme::{mix_rgb, ThemeColors, ThemePreset};
use eframe::egui;
use std::path::Path;

const DEFAULT_SCROLL_SPEED: f32 = 1.8;
const LABEL_COL_W: f32 = 124.0;
const SLIDER_VALUE_RESERVE: f32 = 82.0;
const THEME_GAP: f32 = 6.0;
const THEME_CARD_H: f32 = 86.0;
const MAX_SCROLL_H: f32 = 628.0;

#[derive(Clone, Debug, PartialEq)]
pub enum PrefsAction {
    ImportFont,
    RemoveFont(String),
    /// Catalogue "Download" button: install the family without changing the
    /// current selection.
    DownloadOptionalFont(String),
    /// Drop-down click on an uninstalled/downloading family: install it (if
    /// needed) and select it once the download succeeds.
    SelectOptionalFont(String),
    /// Catalogue "Remove" button for a downloaded family.
    RemoveOptionalFont(String),
    ImportLibrary,
    ExportLibrary,
    ResetDefaults,
    OpenDataFolder,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct PrefsOutcome {
    pub changed: bool,
    pub typography_changed: bool,
    pub library_toggled: Option<bool>,
    pub action: Option<PrefsAction>,
}

/// Transient view state: the inline reset confirmation is the only state the
/// panel owns. Everything else lives in `AppSettings` or the caller.
pub struct PrefsUi {
    confirm_reset: bool,
}

impl Default for PrefsUi {
    fn default() -> Self {
        Self::new()
    }
}

impl PrefsUi {
    pub fn new() -> Self {
        Self {
            confirm_reset: false,
        }
    }

    /// Shows the "Settings" window when `*open` is true. `font_label` is the
    /// resolved font's friendly name, `status` an optional notice (for example
    /// the result of a font import) and `data_dir` the storage folder.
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
    ) -> PrefsOutcome {
        let mut out = PrefsOutcome::default();
        if !*open {
            self.confirm_reset = false;
            return out;
        }
        let screen = ctx.screen_rect();
        // Leave room for the title bar, window margin and status banner so the
        // dialog still fits the app's 420 px minimum window height.
        let scroll_h = (screen.height() - 132.0).clamp(160.0, MAX_SCROLL_H);
        egui::Window::new("Settings")
            .open(open)
            .collapsible(false)
            .resizable(true)
            .vscroll(false)
            .hscroll(false)
            .default_size([520.0, 680.0])
            .min_width(430.0)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(screen.center())
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                ui.spacing_mut().button_padding = egui::vec2(9.0, 4.0);
                if let Some(status) = status.map(str::trim).filter(|s| !s.is_empty()) {
                    status_banner(ui, colors, status);
                    ui.add_space(2.0);
                }
                let _ = egui::ScrollArea::vertical()
                    .id_salt("ketab_prefs_scroll")
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                        ui.spacing_mut().button_padding = egui::vec2(9.0, 4.0);
                        ui.set_width(ui.available_width());
                        self.appearance_section(ui, settings, colors, &mut out);
                        self.reading_section(
                            ui, settings, colors, font_label, data_dir, downloads, &mut out,
                        );
                        library_section(ui, settings, colors, data_dir, &mut out);
                        performance_section(ui, settings, colors, &mut out);
                        self.data_section(ui, colors, data_dir, &mut out);
                    });
            });
        if !*open {
            self.confirm_reset = false;
        }
        out
    }

    fn appearance_section(
        &mut self,
        ui: &mut egui::Ui,
        settings: &mut AppSettings,
        colors: &ThemeColors,
        out: &mut PrefsOutcome,
    ) {
        section_card(ui, colors, |ui| {
            section_title(ui, colors, "Appearance");
            caption(
                ui,
                colors,
                "Pick a look for Ketab. Changes apply immediately.",
            );
            ui.add_space(2.0);

            let card_w = ((ui.available_width() - THEME_GAP * 4.0) / 5.0)
                .floor()
                .max(56.0);
            let mut chosen: Option<ThemePreset> = None;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = THEME_GAP;
                for preset in ThemePreset::ALL {
                    // Custom previews the palette Custom would use right now:
                    // the active custom palette, or the current preset it
                    // would be seeded from.
                    let swatch = if preset == ThemePreset::Custom {
                        settings.colors()
                    } else {
                        ThemeColors::preset(preset)
                    };
                    let selected = settings.theme == preset;
                    if theme_card(ui, card_w, THEME_CARD_H, preset, selected, swatch, colors)
                        .clicked()
                    {
                        chosen = Some(preset);
                    }
                }
            });
            if let Some(preset) = chosen {
                if select_theme(settings, preset) {
                    out.changed = true;
                }
            }

            ui.add_space(4.0);
            let dimmer = slider_row(ui, colors, "Window dimmer", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.dim_percent, 0..=75)
                        .suffix("%")
                        .fixed_decimals(0),
                )
            });
            if dimmer {
                out.changed = true;
            }
            caption(ui, colors, "Dims the entire Ketab window — title bar, toolbar, panels and page — together for comfortable reading in dark rooms. 0% turns the dimmer off.");

            ui.add_space(2.0);
            let contrast = slider_row(ui, colors, "Text contrast", |ui| {
                ui.add(
                    egui::Slider::new(
                        &mut settings.text_contrast,
                        crate::settings::MIN_TEXT_CONTRAST..=crate::settings::MAX_TEXT_CONTRAST,
                    )
                    .suffix("%")
                    .fixed_decimals(0),
                )
            });
            if contrast {
                out.changed = true;
            }
            caption(ui, colors, "Strengthens neutral book text against its paper so letters look crisper and easier to read. 0% keeps the original look; coloured artwork, photos and the interface stay unchanged.");

            divider(ui, colors);
            ui.label(
                egui::RichText::new("Custom colours")
                    .color(rgb(colors.text))
                    .strong()
                    .size(14.0),
            );
            caption(
                ui,
                colors,
                "Fine-tune every surface. Editing any colour switches to the Custom theme.",
            );
            ui.add_space(2.0);

            let original = settings.colors();
            let mut palette = original;
            let gap = 12.0;
            let cell_w = ((ui.available_width() - gap) / 2.0).floor().max(120.0);
            let mut edited = false;
            // Row-major pairs: [background, panels], [cards, chrome text],
            // [muted text, accent], [paper, ink].
            let rows: [[(&str, &str, fn(&mut ThemeColors) -> &mut [u8; 3]); 2]; 4] = [
                [
                    (
                        "Background",
                        "App background — the space behind the pages",
                        |p| &mut p.app_bg,
                    ),
                    ("Panels", "Toolbar and panel backgrounds", |p| &mut p.chrome),
                ],
                [
                    ("Cards", "Cards, inputs and raised fields", |p| &mut p.card),
                    ("Chrome text", "Primary text on toolbars and panels", |p| {
                        &mut p.text
                    }),
                ],
                [
                    ("Muted text", "Secondary text and captions", |p| {
                        &mut p.muted
                    }),
                    ("Accent", "Selection, links and focus rings", |p| {
                        &mut p.accent
                    }),
                ],
                [
                    ("Page paper", "Paper colour of rendered pages", |p| {
                        &mut p.paper
                    }),
                    ("Page ink", "Default text colour on rendered pages", |p| {
                        &mut p.ink
                    }),
                ],
            ];
            for row in rows {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (label, tip, field) in row {
                        edited |=
                            color_control(ui, colors, label, tip, field(&mut palette), cell_w);
                    }
                });
            }
            ui.add_space(2.0);
            palette_preview(ui, &palette);
            ui.add_space(4.0);
            let reset = ui
                .add(egui::Button::new("Reset custom colours to Day"))
                .on_hover_text(
                    "Replace the custom palette with the Day palette and switch to Custom.",
                );
            if reset.clicked() && reset_custom_to_day(settings) {
                out.changed = true;
            }
            if edited && commit_custom_palette(settings, &original, &palette) {
                out.changed = true;
            }
        });
    }

    fn reading_section(
        &mut self,
        ui: &mut egui::Ui,
        settings: &mut AppSettings,
        colors: &ThemeColors,
        font_label: &str,
        data_dir: &Path,
        downloads: &FontDownloads,
        out: &mut PrefsOutcome,
    ) {
        section_card(ui, colors, |ui| {
            section_title(ui, colors, "Reading");
            // The stored range is 0.25..=5.0; the UI offers 0.5..=4.0. "Edits"
            // clamping leaves an out-of-range saved value untouched until the
            // user actually drags or types a new one.
            let speed = slider_row(ui, colors, "Scroll speed", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.scroll_speed, 0.5..=4.0)
                        .suffix("×")
                        .fixed_decimals(2)
                        .clamping(egui::SliderClamping::Edits),
                )
            });
            if speed {
                out.changed = true;
            }
            caption(
                ui,
                colors,
                "1.8× default — faster than the original; drag or type to change.",
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let reset = ui
                    .add_enabled(
                        (settings.scroll_speed - DEFAULT_SCROLL_SPEED).abs() > 1e-4,
                        egui::Button::new("Reset to 1.8×"),
                    )
                    .on_hover_text("Restore the default scroll speed")
                    .on_disabled_hover_text("Already at the default speed");
                if reset.clicked() {
                    settings.scroll_speed = DEFAULT_SCROLL_SPEED;
                    out.changed = true;
                }
            });

            divider(ui, colors);
            ui.label(
                egui::RichText::new("Document text (EPUB)")
                    .color(rgb(colors.text))
                    .strong()
                    .size(14.0),
            );
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                caption(ui, colors, "Current font:");
                let label = egui::Label::new(
                    egui::RichText::new(elide(font_label, 40))
                        .color(rgb(colors.accent))
                        .size(12.0),
                )
                .wrap_mode(egui::TextWrapMode::Extend);
                let _ = ui.add(label).on_hover_text(font_label);
            });
            ui.add_space(2.0);

            let custom = &settings.font.custom;
            let shown = elide(family_display_name(&settings.font.family, custom), 24);
            let mut chosen_family: Option<String> = None;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let _ = ui.allocate_ui_with_layout(
                    egui::vec2(LABEL_COL_W, 24.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let _ = ui.add(
                            egui::Label::new(egui::RichText::new("Font family").color(rgb(colors.text)).size(13.5))
                                .wrap_mode(egui::TextWrapMode::Extend),
                        );
                    },
                );
                let combo_w = (ui.available_width() - 116.0).clamp(96.0, 190.0);
                egui::ComboBox::from_id_salt("ketab_prefs_font_family")
                    .selected_text(egui::RichText::new(shown).color(rgb(colors.text)))
                    .width(combo_w)
                    // Tall enough to show the generic choices and all seven
                    // optional families at once; imported fonts scroll below.
                    .height(288.0)
                    .show_ui(ui, |ui| {
                        for (key, title) in GENERIC_FONTS {
                            if ui.selectable_label(family_matches(&settings.font.family, key), title).clicked() {
                                chosen_family = Some(key.to_owned());
                            }
                        }
                        ui.separator();
                        menu_heading(ui, "Optional reading fonts");
                        for entry in &OPTIONAL_FONTS {
                            let progress = downloads.progress(entry.key);
                            let installed = is_installed(data_dir, entry.key);
                            let selected = family_matches(&settings.font.family, entry.key);
                            let (text, tip) = optional_menu_entry(entry, progress, installed);
                            let response = ui.selectable_label(selected, text).on_hover_text(tip);
                            if response.clicked() {
                                if installed && progress.is_none() {
                                    chosen_family = Some(entry.key.to_owned());
                                } else {
                                    queue_action(out, PrefsAction::SelectOptionalFont(entry.key.to_owned()));
                                }
                            }
                        }
                        if !settings.font.custom.is_empty() {
                            ui.separator();
                            menu_heading(ui, "Your fonts");
                            for entry in &settings.font.custom {
                                let key = format!("custom:{}", entry.id);
                                let name = if entry.name.trim().is_empty() { "Custom font" } else { entry.name.trim() };
                                if ui.selectable_label(family_matches(&settings.font.family, &key), name).clicked() {
                                    chosen_family = Some(key);
                                }
                            }
                        }
                    });
                let add = ui.add(egui::Button::new("+ Add font…")).on_hover_text(
                    "Import a TrueType (.ttf) or OpenType (.otf) font file. Ketab keeps its own copy in your data folder.",
                );
                if add.clicked() {
                    queue_action(out, PrefsAction::ImportFont);
                }
            });
            if let Some(key) = chosen_family {
                if !family_matches(&settings.font.family, &key) {
                    settings.font.family = key;
                    out.typography_changed = true;
                    out.changed = true;
                }
            }
            if let Some(entry) = optional(&settings.font.family) {
                let status = if is_installed(data_dir, entry.key) {
                    "Downloaded to your Ketab data folder; works offline."
                } else if downloads.progress(entry.key).is_some() {
                    "Downloading now; it will be ready offline once installed."
                } else {
                    "Not downloaded yet — choose it in the font list to download."
                };
                caption(
                    ui,
                    colors,
                    &format!("{} · {}. {status}", entry.category, entry.blurb),
                );
            }
            if let Some(entry) = selected_custom(&settings.font.family, &settings.font.custom) {
                let id = entry.id.clone();
                let name = elide(
                    if entry.name.trim().is_empty() {
                        "Custom font"
                    } else {
                        entry.name.trim()
                    },
                    26,
                );
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let _ = ui.add(
                        egui::Label::new(egui::RichText::new(format!("Custom font: {name}")).color(rgb(colors.muted)).size(12.0))
                            .wrap_mode(egui::TextWrapMode::Extend),
                    );
                    let remove = ui.add(egui::Button::new("Remove custom font")).on_hover_text(
                        "Deletes Ketab's copy of this font and switches back to a built-in font. Your original file is not touched.",
                    );
                    if remove.clicked() {
                        queue_action(out, PrefsAction::RemoveFont(id));
                    }
                });
            } else if !settings.font.custom.is_empty() {
                caption(
                    ui,
                    colors,
                    "Tip: select a custom font in the list to remove it.",
                );
            }

            ui.add_space(2.0);
            let mut typography = false;
            typography |= slider_row(ui, colors, "Font size", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.font.size, 16.0..=64.0)
                        .suffix(" pt")
                        .fixed_decimals(0),
                )
            });
            typography |= slider_row(ui, colors, "Line spacing", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.font.line_spacing, 1.0..=2.6)
                        .suffix("×")
                        .fixed_decimals(2),
                )
            });
            typography |= slider_row(ui, colors, "Letter spacing", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.font.letter_spacing, -1.0..=4.0)
                        .suffix(" px")
                        .fixed_decimals(2),
                )
            });
            typography |= slider_row(ui, colors, "Paragraph spacing", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.font.paragraph_spacing, 0.0..=32.0)
                        .suffix(" px")
                        .fixed_decimals(0),
                )
            });
            if typography {
                out.typography_changed = true;
                out.changed = true;
            }
            ui.add_space(2.0);
            caption(ui, colors, "PDFs keep their original page layout. Typography changes reflow EPUB books automatically.");

            divider(ui, colors);
            ui.label(
                egui::RichText::new("Optional reading fonts")
                    .color(rgb(colors.text))
                    .strong()
                    .size(14.0),
            );
            caption(
                ui,
                colors,
                &format!(
                    "Free, open-source reading fonts you can download once and then use offline. Saved in your Ketab data folder, not in the app. About {} in total.",
                    format_size(OPTIONAL_FONTS.iter().map(|entry| entry.download_bytes).sum())
                ),
            );
            ui.add_space(2.0);
            for entry in &OPTIONAL_FONTS {
                optional_font_row(
                    ui,
                    colors,
                    entry,
                    &settings.font.family,
                    data_dir,
                    downloads,
                    out,
                );
            }
        });
    }

    fn data_section(
        &mut self,
        ui: &mut egui::Ui,
        colors: &ThemeColors,
        data_dir: &Path,
        out: &mut PrefsOutcome,
    ) {
        section_card(ui, colors, |ui| {
            section_title(ui, colors, "Data & storage");
            caption(
                ui,
                colors,
                "Ketab keeps your settings, fonts and library on this computer.",
            );
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new("Settings file")
                    .color(rgb(colors.muted))
                    .size(12.0),
            );
            path_label(ui, colors, &data_dir.join("settings.json"));
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let open_folder = ui.add(egui::Button::new("Open data folder")).on_hover_text(
                    "Open the folder that contains settings, fonts and library data.",
                );
                if open_folder.clicked() {
                    queue_action(out, PrefsAction::OpenDataFolder);
                }
                if !self.confirm_reset {
                    let reset = ui
                        .add(egui::Button::new("Reset all settings"))
                        .on_hover_text("Restore every preference to its default value.");
                    if reset.clicked() {
                        self.confirm_reset = true;
                    }
                }
            });
            if self.confirm_reset {
                ui.add_space(4.0);
                let danger = [178, 56, 56];
                let _ = egui::Frame::new()
                    .fill(mix(colors.card, danger, 0.10))
                    .stroke(egui::Stroke::new(1.0_f32, mix(colors.card, danger, 0.45)))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(egui::RichText::new("Reset all settings to their defaults?").color(rgb(colors.text)).strong().size(13.0));
                        caption(ui, colors, "Every preference returns to its default. Nothing is deleted from your data folder.");
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let confirm = egui::Button::new(
                                egui::RichText::new("Confirm reset").color(egui::Color32::from_rgb(255, 246, 244)).strong(),
                            )
                            .fill(rgb(danger));
                            if ui.add(confirm).on_hover_text("Apply the default settings now").clicked() {
                                self.confirm_reset = false;
                                queue_action(out, PrefsAction::ResetDefaults);
                            }
                            if ui.button("Cancel").clicked() {
                                self.confirm_reset = false;
                            }
                        });
                    });
            }
            // Any other button action cancels a pending reset confirmation.
            if out.action.is_some() {
                self.confirm_reset = false;
            }
        });
    }
}

fn library_section(
    ui: &mut egui::Ui,
    settings: &mut AppSettings,
    colors: &ThemeColors,
    data_dir: &Path,
    out: &mut PrefsOutcome,
) {
    section_card(ui, colors, |ui| {
        section_title(ui, colors, "Library");
        let enable = ui.checkbox(
            &mut settings.library_enabled,
            egui::RichText::new("Enable library")
                .color(rgb(colors.text))
                .strong(),
        );
        if enable.changed() {
            out.changed = true;
            out.library_toggled = Some(settings.library_enabled);
        }
        ui.add_space(2.0);
        caption(
            ui,
            colors,
            "Off by default to keep Ketab lightweight. When enabled, you can catalog books/folders with covers, favorites, categories, read state, trash and import/export. Everything stays on this computer.",
        );
        ui.add_space(4.0);
        let enabled = settings.library_enabled;
        ui.horizontal_wrapped(|ui| {
            let import = ui
                .add_enabled(enabled, egui::Button::new("Import library…"))
                .on_disabled_hover_text("Enable library first");
            if import.clicked() {
                queue_action(out, PrefsAction::ImportLibrary);
            }
            let export = ui
                .add_enabled(enabled, egui::Button::new("Export library…"))
                .on_disabled_hover_text("Enable library first");
            if export.clicked() {
                queue_action(out, PrefsAction::ExportLibrary);
            }
        });
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("Library file")
                .color(rgb(colors.muted))
                .size(12.0),
        );
        path_label(ui, colors, &data_dir.join("library.json"));
        caption(ui, colors, "Settings and library are saved automatically. Turning the library off does not delete saved library data.");
    });
}

fn performance_section(
    ui: &mut egui::Ui,
    settings: &mut AppSettings,
    colors: &ThemeColors,
    out: &mut PrefsOutcome,
) {
    section_card(ui, colors, |ui| {
        section_title(ui, colors, "Performance");
        caption(
            ui,
            colors,
            "Choose how much memory and processing power Ketab may use.",
        );
        ui.add_space(2.0);
        let mut changed = false;
        for (mode, title, description) in [
            (PerformanceMode::Auto, "Auto (recommended)", "Adapts caches and worker threads to this computer."),
            (
                PerformanceMode::LowMemory,
                "Low memory",
                "Fewer render threads, smaller caches and lower image-resolution ceilings for older or low-RAM PCs.",
            ),
            (PerformanceMode::Quality, "Quality", "More workers and larger caches for fast machines."),
        ] {
            let response = ui.radio_value(&mut settings.performance, mode, egui::RichText::new(title).color(rgb(colors.text)).size(13.5));
            changed |= response.changed();
            ui.horizontal(|ui| {
                ui.add_space(22.0);
                let text = egui::Label::new(egui::RichText::new(description).color(rgb(colors.muted)).size(12.0)).wrap_mode(egui::TextWrapMode::Wrap);
                let _ = ui.add(text);
            });
            ui.add_space(2.0);
        }
        if changed {
            out.changed = true;
        }
        caption(ui, colors, "Ketab renders pages on the CPU and uses OpenGL 3.1 (software OpenGL fallback is supported).");
    });
}

// ---------------------------------------------------------------------------
// State transitions (kept free of egui so they can be unit-tested)
// ---------------------------------------------------------------------------

/// Selects a theme. Moving from a preset to Custom starts from the palette of
/// that preset; switching between presets never touches the stored custom one.
fn select_theme(settings: &mut AppSettings, preset: ThemePreset) -> bool {
    if settings.theme == preset {
        return false;
    }
    if preset == ThemePreset::Custom {
        settings.custom_theme = settings.colors();
    }
    settings.theme = preset;
    true
}

/// Commits an edited custom palette: any real change switches to Custom.
fn commit_custom_palette(
    settings: &mut AppSettings,
    original: &ThemeColors,
    edited: &ThemeColors,
) -> bool {
    if edited == original {
        return false;
    }
    settings.custom_theme = *edited;
    settings.theme = ThemePreset::Custom;
    true
}

fn reset_custom_to_day(settings: &mut AppSettings) -> bool {
    let day = ThemeColors::preset(ThemePreset::Day);
    if settings.theme == ThemePreset::Custom && settings.custom_theme == day {
        return false;
    }
    settings.custom_theme = day;
    settings.theme = ThemePreset::Custom;
    true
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
        Some(entry) if !entry.name.trim().is_empty() => entry.name.as_str(),
        Some(_) => "Custom font",
        None => "Unavailable font",
    }
}

/// Text and hover description for an optional family in a font drop-down.
fn optional_menu_entry(
    entry: &crate::fonts::OptionalFont,
    progress: Option<DownloadProgress>,
    installed: bool,
) -> (String, String) {
    if let Some(progress) = progress {
        (
            format!("{} — downloading… {}%", entry.label, progress.percent()),
            format!(
                "{} — {}. Downloading {} of {} ({}%).",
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

/// One catalogue row in Settings -> Reading: name, category, size, character
/// description and the current optional state with its Download/Remove control.
fn optional_font_row(
    ui: &mut egui::Ui,
    colors: &ThemeColors,
    entry: &crate::fonts::OptionalFont,
    current_family: &str,
    data_dir: &Path,
    downloads: &FontDownloads,
    out: &mut PrefsOutcome,
) {
    let progress = downloads.progress(entry.key);
    let installed = is_installed(data_dir, entry.key);
    let selected = current_family == entry.key;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let right_w = 136.0;
        let left_w = (ui.available_width() - right_w - 10.0).max(150.0);
        ui.allocate_ui_with_layout(egui::vec2(left_w, 42.0), egui::Layout::top_down(egui::Align::LEFT), |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(5.0, 1.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let _ = ui.add(
                    egui::Label::new(egui::RichText::new(entry.label).color(rgb(colors.text)).strong().size(13.0))
                        .wrap_mode(egui::TextWrapMode::Extend),
                );
                let meta = if selected {
                    format!("{} · {} · in use", entry.category, format_size(entry.download_bytes))
                } else {
                    format!("{} · {}", entry.category, format_size(entry.download_bytes))
                };
                let _ = ui.add(egui::Label::new(egui::RichText::new(meta).color(rgb(colors.muted)).size(11.0)).wrap_mode(egui::TextWrapMode::Extend));
            });
            caption(ui, colors, entry.blurb);
        });
        ui.allocate_ui_with_layout(egui::vec2(right_w, 42.0), egui::Layout::top_down(egui::Align::RIGHT), |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 2.0);
            if let Some(progress) = progress {
                let _ = ui.add(
                    egui::Label::new(egui::RichText::new(format!("Downloading… {}%", progress.percent())).color(rgb(colors.accent)).size(11.5).strong())
                        .wrap_mode(egui::TextWrapMode::Extend),
                );
                let _ = ui.add(egui::ProgressBar::new(progress.percent() as f32 / 100.0).desired_width(right_w).desired_height(6.0).fill(rgb(colors.accent)));
            } else if installed {
                let _ = ui.add(egui::Label::new(egui::RichText::new("Installed").color(rgb(colors.accent)).size(11.5).strong()).wrap_mode(egui::TextWrapMode::Extend));
                let remove = ui
                    .add(egui::Button::new("Remove"))
                    .on_hover_text("Delete Ketab's downloaded copy of this font. You can download it again later.");
                if remove.clicked() {
                    queue_action(out, PrefsAction::RemoveOptionalFont(entry.key.to_owned()));
                }
            } else {
                let _ = ui.add(egui::Label::new(egui::RichText::new("Not downloaded").color(rgb(colors.muted)).size(11.5)).wrap_mode(egui::TextWrapMode::Extend));
                let download = ui.add(egui::Button::new("Download")).on_hover_text(format!(
                    "Download {} ({}). Internet is needed once; it then works offline.",
                    entry.label,
                    format_size(entry.download_bytes)
                ));
                if download.clicked() {
                    queue_action(out, PrefsAction::DownloadOptionalFont(entry.key.to_owned()));
                }
            }
        });
    });
    ui.add_space(4.0);
}

/// Non-interactive group heading inside the font drop-down.
fn menu_heading(ui: &mut egui::Ui, text: &str) {
    let _ =
        ui.add(egui::Label::new(egui::RichText::new(text).size(11.0).strong()).selectable(false));
}

fn elide(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut short: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    short.push('…');
    short
}

fn queue_action(out: &mut PrefsOutcome, action: PrefsAction) {
    if out.action.is_none() {
        out.action = Some(action);
    }
}

// ---------------------------------------------------------------------------
// Theme-aware painting and small layout helpers
// ---------------------------------------------------------------------------

fn rgb(rgb: [u8; 3]) -> egui::Color32 {
    ThemeColors::egui_color(rgb)
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> egui::Color32 {
    rgb(mix_rgb(a, b, t))
}

fn section_card(ui: &mut egui::Ui, colors: &ThemeColors, add_contents: impl FnOnce(&mut egui::Ui)) {
    let _ = egui::Frame::new()
        .fill(rgb(colors.card))
        .stroke(egui::Stroke::new(
            1.0_f32,
            mix(colors.card, colors.text, 0.12),
        ))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

fn section_title(ui: &mut egui::Ui, colors: &ThemeColors, title: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (bar, _) = ui.allocate_exact_size(egui::vec2(4.0, 17.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(bar, egui::CornerRadius::same(2), rgb(colors.accent));
        let _ = ui.add(
            egui::Label::new(
                egui::RichText::new(title)
                    .color(rgb(colors.text))
                    .size(16.0)
                    .strong(),
            )
            .wrap_mode(egui::TextWrapMode::Extend),
        );
    });
    ui.add_space(1.0);
}

fn caption(ui: &mut egui::Ui, colors: &ThemeColors, text: &str) {
    let _ = ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .color(rgb(colors.muted))
                .size(12.0),
        )
        .wrap_mode(egui::TextWrapMode::Wrap),
    );
}

fn divider(ui: &mut egui::Ui, colors: &ThemeColors) {
    ui.add_space(4.0);
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(
        rect,
        egui::CornerRadius::same(0),
        mix(colors.card, colors.text, 0.10),
    );
    ui.add_space(4.0);
}

fn path_label(ui: &mut egui::Ui, colors: &ThemeColors, path: &Path) {
    let test = egui::RichText::new(path.display().to_string())
        .color(rgb(colors.muted))
        .monospace()
        .size(11.5);
    let _ = ui.add(egui::Label::new(test).wrap_mode(egui::TextWrapMode::Wrap));
}

/// A compact label + slider row. The slider stretches to the card width and
/// keeps room for its editable numeric value.
fn slider_row(
    ui: &mut egui::Ui,
    colors: &ThemeColors,
    label: &str,
    add_control: impl FnOnce(&mut egui::Ui) -> egui::Response,
) -> bool {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let _ = ui.allocate_ui_with_layout(
            egui::vec2(LABEL_COL_W, 22.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let _ = ui.add(
                    egui::Label::new(
                        egui::RichText::new(label)
                            .color(rgb(colors.text))
                            .size(13.5),
                    )
                    .wrap_mode(egui::TextWrapMode::Extend),
                );
            },
        );
        ui.spacing_mut().slider_width = (ui.available_width() - SLIDER_VALUE_RESERVE).max(60.0);
        add_control(ui)
    })
    .inner
    .changed()
}

fn color_control(
    ui: &mut egui::Ui,
    colors: &ThemeColors,
    label: &str,
    tip: &str,
    value: &mut [u8; 3],
    cell_w: f32,
) -> bool {
    let hex = format!("#{:02X}{:02X}{:02X}", value[0], value[1], value[2]);
    let mut changed = false;
    ui.allocate_ui_with_layout(
        egui::vec2(cell_w, 26.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.spacing_mut().interact_size = egui::vec2(34.0, 24.0);
            let label_w = (cell_w - 34.0 - 6.0 - 52.0 - 6.0 - 2.0).max(48.0);
            let _ = ui.allocate_ui_with_layout(
                egui::vec2(label_w, 24.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    let text = egui::Label::new(
                        egui::RichText::new(label)
                            .color(rgb(colors.text))
                            .size(13.0),
                    )
                    .truncate();
                    let _ = ui.add(text).on_hover_text(tip);
                },
            );
            let button = egui::color_picker::color_edit_button_srgb(ui, value)
                .on_hover_text(format!("{tip}\n{hex} · click to edit"));
            changed = button.changed();
            let hex_text = egui::Label::new(
                egui::RichText::new(hex)
                    .color(rgb(colors.muted))
                    .monospace()
                    .size(11.0),
            )
            .wrap_mode(egui::TextWrapMode::Extend);
            let _ = ui.add(hex_text);
        },
    );
    changed
}

/// A small selectable theme card with a miniature reader window: chrome
/// behind a paper page with ink lines, an accent pill and muted captions.
fn theme_card(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    preset: ThemePreset,
    selected: bool,
    palette: ThemeColors,
    colors: &ThemeColors,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::RadioButton,
            true,
            selected,
            preset.label(),
        )
    });
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let painter = ui.painter_at(rect);
    let hovered = response.hovered();
    let fill = if selected {
        mix(colors.card, colors.accent, 0.12)
    } else if hovered {
        mix(colors.card, colors.accent, 0.05)
    } else {
        rgb(colors.card)
    };
    let border = if selected {
        rgb(colors.accent)
    } else if hovered {
        mix(colors.card, colors.accent, 0.60)
    } else {
        mix(colors.card, colors.text, 0.16)
    };
    let radius = egui::CornerRadius::same(9);
    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(
        rect,
        radius,
        egui::Stroke::new(if selected { 2.0_f32 } else { 1.0_f32 }, border),
        egui::StrokeKind::Inside,
    );

    let pad = 8.0;
    let thumb_w = (width - pad * 2.0).max(16.0);
    let thumb = egui::Rect::from_min_size(
        egui::pos2(rect.left() + pad, rect.top() + pad),
        egui::vec2(thumb_w, 42.0),
    );
    painter.rect_filled(thumb, egui::CornerRadius::same(5), rgb(palette.chrome));
    painter.rect_stroke(
        thumb,
        egui::CornerRadius::same(5),
        egui::Stroke::new(1.0_f32, mix(palette.chrome, palette.text, 0.16)),
        egui::StrokeKind::Inside,
    );

    let inset = 6.0;
    let inner_w = (thumb_w - inset * 2.0).max(8.0);
    let page_w = (inner_w * 0.56).max(8.0);
    let page = egui::Rect::from_min_size(
        egui::pos2(thumb.left() + inset, thumb.top() + 6.0),
        egui::vec2(page_w, (thumb.height() - 12.0).max(8.0)),
    );
    painter.rect_filled(page, egui::CornerRadius::same(2), rgb(palette.paper));
    painter.rect_stroke(
        page,
        egui::CornerRadius::same(2),
        egui::Stroke::new(1.0_f32, mix(palette.paper, palette.ink, 0.22)),
        egui::StrokeKind::Inside,
    );
    let ink = rgb(palette.ink);
    let line_h = (page.height() * 0.065).clamp(1.5, 2.2);
    for (index, fraction) in [1.0_f32, 0.82, 0.56].into_iter().enumerate() {
        let origin = egui::pos2(
            page.left() + page.width() * 0.18,
            page.top() + page.height() * (0.24 + 0.20 * index as f32),
        );
        let line =
            egui::Rect::from_min_size(origin, egui::vec2(page.width() * 0.64 * fraction, line_h));
        painter.rect_filled(line, egui::CornerRadius::same(1), ink);
    }
    let accent_w = (inner_w - page_w - 4.0).clamp(7.0, 18.0);
    let accent = egui::Rect::from_min_size(
        egui::pos2(thumb.right() - inset - accent_w, thumb.top() + 10.0),
        egui::vec2(accent_w, 5.0),
    );
    painter.rect_filled(accent, egui::CornerRadius::same(2), rgb(palette.accent));
    let muted = rgb(palette.muted);
    for index in 0..2 {
        let line_w = accent_w * if index == 0 { 1.0 } else { 0.68 };
        let origin = egui::pos2(
            thumb.right() - inset - line_w,
            accent.bottom() + 5.0 + index as f32 * 5.0,
        );
        painter.rect_filled(
            egui::Rect::from_min_size(origin, egui::vec2(line_w, 1.6)),
            egui::CornerRadius::same(1),
            muted,
        );
    }

    let label_color = if selected || hovered {
        rgb(colors.text)
    } else {
        mix(colors.text, colors.muted, 0.35)
    };
    painter.text(
        egui::pos2(
            rect.center().x,
            thumb.bottom() + (rect.bottom() - thumb.bottom()) * 0.5,
        ),
        egui::Align2::CENTER_CENTER,
        preset.label(),
        egui::FontId::proportional(12.0),
        label_color,
    );
    response
}

/// Live reading preview painted with the palette currently being edited, so
/// paper/ink changes are visible while the colour picker is still open.
fn palette_preview(ui: &mut egui::Ui, palette: &ThemeColors) {
    let paper = rgb(palette.paper);
    let ink = rgb(palette.ink);
    let _ = egui::Frame::new()
        .fill(paper)
        .stroke(egui::Stroke::new(1.0_f32, mix(palette.paper, palette.ink, 0.20)))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 3.0);
            ui.horizontal(|ui| {
                let _ = ui.add(egui::Label::new(egui::RichText::new("Preview").color(mix(palette.ink, palette.paper, 0.35)).size(11.0)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(28.0, 6.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, egui::CornerRadius::same(3), rgb(palette.accent));
                });
            });
            let _ = ui.add(egui::Label::new(egui::RichText::new("A quiet page, in your own colours.").color(ink).size(17.0)));
            let _ = ui.add(
                egui::Label::new(egui::RichText::new("Body text is drawn in ink on paper. Choose colours that feel easy on your eyes.").color(ink).size(12.0))
                    .wrap_mode(egui::TextWrapMode::Wrap),
            );
        });
}

/// Notice banner shown above the scrolling content so font import feedback is
/// always visible, whichever section the user is looking at.
fn status_banner(ui: &mut egui::Ui, colors: &ThemeColors, text: &str) {
    let _ = egui::Frame::new()
        .fill(mix(colors.card, colors.accent, 0.14))
        .stroke(egui::Stroke::new(
            1.0_f32,
            mix(colors.card, colors.accent, 0.45),
        ))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (bar, _) = ui.allocate_exact_size(egui::vec2(3.0, 17.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(bar, egui::CornerRadius::same(2), rgb(colors.accent));
                let notice =
                    egui::Label::new(egui::RichText::new(text).color(rgb(colors.text)).size(12.5))
                        .wrap_mode(egui::TextWrapMode::Wrap);
                let _ = ui.add(notice);
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT_TEST_DIR: AtomicU32 = AtomicU32::new(0);

    struct TestDir(std::path::PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let n = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("ketab-prefs-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn install_fixture(data_dir: &Path, key: &str) {
        let assets: Vec<Vec<u8>> = crate::fonts::FACE_ROLES
            .iter()
            .map(|role| {
                let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join(format!("assets/fonts/{key}/{role}.deflate"));
                std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
            })
            .collect();
        crate::fonts::store_optional_family(data_dir, key, &assets).expect("fixture installs");
    }

    fn test_font(id: &str, name: &str) -> CustomFont {
        CustomFont {
            id: id.to_owned(),
            name: name.to_owned(),
            file: format!("{id}.ttf"),
        }
    }

    fn frame(ctx: &egui::Context, screen: egui::Rect, mut run: impl FnMut(&egui::Context)) {
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| run(ctx));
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

    /// One rendered Settings frame at a fresh synthetic time; `font_label` is
    /// deliberately not a catalogue label so painted font names are unambiguous.
    fn settings_frame(
        ctx: &egui::Context,
        screen: egui::Rect,
        time: &mut f64,
        prefs: &mut PrefsUi,
        s: &mut AppSettings,
        open: &mut bool,
        data_dir: &Path,
        downloads: &FontDownloads,
        events: Vec<egui::Event>,
    ) -> (PrefsOutcome, egui::FullOutput) {
        *time += 1.0 / 60.0;
        let colors = s.colors();
        let mut outcome = PrefsOutcome::default();
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(*time),
                predicted_dt: 1.0 / 60.0,
                events,
                ..Default::default()
            },
            |ctx| {
                outcome = prefs.show(
                    ctx,
                    open,
                    s,
                    &colors,
                    "Preview label",
                    data_dir,
                    downloads,
                    None,
                );
            },
        );
        (outcome, output)
    }

    fn click_settings(
        ctx: &egui::Context,
        screen: egui::Rect,
        time: &mut f64,
        prefs: &mut PrefsUi,
        s: &mut AppSettings,
        open: &mut bool,
        data_dir: &Path,
        downloads: &FontDownloads,
        pos: egui::Pos2,
    ) -> (PrefsOutcome, egui::FullOutput) {
        let _ = settings_frame(
            ctx,
            screen,
            time,
            prefs,
            s,
            open,
            data_dir,
            downloads,
            vec![egui::Event::PointerMoved(pos)],
        );
        let press = egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        };
        let _ = settings_frame(
            ctx,
            screen,
            time,
            prefs,
            s,
            open,
            data_dir,
            downloads,
            vec![press.clone()],
        );
        let release = egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        };
        settings_frame(
            ctx,
            screen,
            time,
            prefs,
            s,
            open,
            data_dir,
            downloads,
            vec![release],
        )
    }

    #[test]
    fn outcome_default_is_inert() {
        let out = PrefsOutcome::default();
        assert!(!out.changed);
        assert!(!out.typography_changed);
        assert_eq!(out.library_toggled, None);
        assert_eq!(out.action, None);
        assert_eq!(
            PrefsAction::RemoveFont("vazir".into()),
            PrefsAction::RemoveFont("vazir".into())
        );
        assert_ne!(PrefsAction::ImportFont, PrefsAction::ExportLibrary);
    }

    #[test]
    fn choosing_custom_seeds_from_current_preset_only_when_not_already_custom() {
        let mut s = AppSettings::default();
        s.custom_theme = ThemeColors::preset(ThemePreset::Night);
        assert!(select_theme(&mut s, ThemePreset::Custom));
        assert_eq!(s.theme, ThemePreset::Custom);
        assert_eq!(s.custom_theme, ThemeColors::preset(ThemePreset::Day));

        // Already Custom: selecting it again never overwrites edits.
        s.custom_theme.accent = [1, 2, 3];
        assert!(!select_theme(&mut s, ThemePreset::Custom));
        assert_eq!(s.custom_theme.accent, [1, 2, 3]);

        // Presets leave the stored custom palette alone.
        assert!(select_theme(&mut s, ThemePreset::LightSepia));
        assert_eq!(s.theme, ThemePreset::LightSepia);
        assert_eq!(s.custom_theme.accent, [1, 2, 3]);
        assert!(!select_theme(&mut s, ThemePreset::LightSepia));

        // Coming back to Custom from that preset starts from its colours.
        assert!(select_theme(&mut s, ThemePreset::Custom));
        assert_eq!(s.custom_theme, ThemeColors::preset(ThemePreset::LightSepia));
    }

    #[test]
    fn every_non_custom_preset_can_seed_custom() {
        for preset in [
            ThemePreset::Day,
            ThemePreset::Night,
            ThemePreset::LightSepia,
            ThemePreset::DarkSepia,
        ] {
            let mut s = AppSettings::default();
            s.theme = preset;
            s.custom_theme = ThemeColors::preset(ThemePreset::Night);
            s.custom_theme.accent = [9, 9, 9];
            let stored = s.custom_theme;
            assert!(
                select_theme(&mut s, ThemePreset::Custom),
                "{} -> Custom should change",
                preset.label()
            );
            assert_eq!(
                s.custom_theme,
                ThemeColors::preset(preset),
                "seed for {}",
                preset.label()
            );
            assert_ne!(stored.accent, s.custom_theme.accent);
        }
    }

    #[test]
    fn editing_a_custom_colour_switches_to_custom_and_keeps_the_seeded_look() {
        let mut s = AppSettings::default();
        s.theme = ThemePreset::DarkSepia;
        let original = s.colors();
        let mut edited = original;
        // No edit: nothing is committed and the preset stays active.
        assert!(!commit_custom_palette(&mut s, &original, &edited));
        assert_eq!(s.theme, ThemePreset::DarkSepia);
        assert_eq!(s.custom_theme, ThemeColors::preset(ThemePreset::Night));

        edited.app_bg[2] = edited.app_bg[2].wrapping_add(24);
        assert!(commit_custom_palette(&mut s, &original, &edited));
        assert_eq!(s.theme, ThemePreset::Custom);
        assert_eq!(s.custom_theme, edited);
        assert_eq!(s.colors(), edited);
        // Every non-edited field still matches the Dark sepia starting point.
        assert_eq!(
            s.custom_theme.paper,
            ThemeColors::preset(ThemePreset::DarkSepia).paper
        );
        // A second edit on the now-active custom palette also sticks.
        let before = s.colors();
        edited.paper = [250, 240, 220];
        assert!(commit_custom_palette(&mut s, &before, &edited));
        assert_eq!(s.custom_theme.paper, [250, 240, 220]);
    }

    #[test]
    fn each_of_the_eight_colours_can_trigger_a_commit() {
        let mutators: [fn(&mut ThemeColors); 8] = [
            |p| p.app_bg = [1, 1, 1],
            |p| p.chrome = [2, 2, 2],
            |p| p.card = [3, 3, 3],
            |p| p.text = [4, 4, 4],
            |p| p.muted = [5, 5, 5],
            |p| p.accent = [6, 6, 6],
            |p| p.paper = [7, 7, 7],
            |p| p.ink = [8, 8, 8],
        ];
        for mutate in mutators {
            let mut s = AppSettings::default();
            s.theme = ThemePreset::Night;
            let original = s.colors();
            let mut edited = original;
            mutate(&mut edited);
            assert_ne!(edited, original);
            assert!(commit_custom_palette(&mut s, &original, &edited));
            assert_eq!(s.theme, ThemePreset::Custom);
            assert_eq!(s.custom_theme, edited);
        }
    }

    #[test]
    fn reset_custom_to_day_switches_theme_but_is_a_noop_when_already_there() {
        let mut s = AppSettings::default();
        s.theme = ThemePreset::Custom;
        s.custom_theme = ThemeColors::preset(ThemePreset::Night);
        assert!(reset_custom_to_day(&mut s));
        assert_eq!(s.theme, ThemePreset::Custom);
        assert_eq!(s.custom_theme, ThemeColors::preset(ThemePreset::Day));
        assert!(!reset_custom_to_day(&mut s));

        // From the Day preset the effective colours are unchanged, but the
        // selected theme and stored palette do change.
        s.theme = ThemePreset::Day;
        s.custom_theme = ThemeColors::preset(ThemePreset::Night);
        assert!(reset_custom_to_day(&mut s));
        assert_eq!(s.theme, ThemePreset::Custom);
        assert_eq!(s.custom_theme, ThemeColors::preset(ThemePreset::Day));
    }

    #[test]
    fn font_family_keys_and_removal_ids() {
        let custom = vec![
            test_font("vazir_1234", "Vazirmatn"),
            test_font("book", "Bookerly"),
            test_font("lora", "My Imported Lora"),
        ];
        for (key, label) in crate::fonts::BUILTIN_FONTS {
            assert!(family_matches(key, key));
            assert_eq!(family_display_name(key, &custom), label);
            assert!(selected_custom(key, &custom).is_none());
            assert!(!family_matches(key, "custom:vazir_1234"));
            for entry in &custom {
                assert!(
                    !family_matches(key, &format!("custom:{}", entry.id)),
                    "{key} is a built-in, never a custom id"
                );
            }
        }
        // Optional families appear with their catalogue labels in catalogue order.
        let optional_pairs: Vec<(&str, &str)> = OPTIONAL_FONTS
            .iter()
            .map(|entry| (entry.key, entry.label))
            .collect();
        assert_eq!(
            crate::fonts::BUILTIN_FONTS[GENERIC_FONTS.len()..],
            optional_pairs[..]
        );
        assert_eq!(family_display_name("lora", &custom), "Lora");
        assert_eq!(
            family_display_name("custom:lora", &custom),
            "My Imported Lora"
        );
        // A legacy bare custom id that now names an optional family resolves to
        // the built-in and is not offered as a removable custom selection.
        assert!(!family_matches("lora", "custom:lora"));
        assert!(family_matches("custom:lora", "custom:lora"));
        assert!(selected_custom("custom:lora", &custom).is_some());
        assert!(selected_custom("lora", &custom).is_none());
        let key = "custom:vazir_1234";
        assert!(family_matches(key, key));
        assert!(
            family_matches("vazir_1234", key),
            "bare ids saved by older versions match"
        );
        assert_eq!(family_display_name(key, &custom), "Vazirmatn");
        assert_eq!(family_display_name("vazir_1234", &custom), "Vazirmatn");
        assert_eq!(
            selected_custom(key, &custom).map(|f| f.id.as_str()),
            Some("vazir_1234")
        );
        assert_eq!(
            selected_custom("vazir_1234", &custom).map(|f| f.id.as_str()),
            Some("vazir_1234")
        );
        assert!(!family_matches("custom:book", key));
        assert!(!family_matches("custom:book", "custom:vazir_1234"));
        // Dangling references show a readable fallback and are not removable.
        assert!(selected_custom("custom:gone", &custom).is_none());
        assert_eq!(
            family_display_name("custom:gone", &custom),
            "Unavailable font"
        );
        assert_eq!(family_display_name("custom:", &custom), "Unavailable font");
        // A custom entry with a blank name still displays.
        let unnamed = vec![test_font("x", "   ")];
        assert_eq!(family_display_name("custom:x", &unnamed), "Custom font");
    }

    #[test]
    fn elide_never_splits_a_character() {
        assert_eq!(elide("Vazirmatn", 24), "Vazirmatn");
        assert_eq!(elide("Vazirmatn", 9), "Vazirmatn");
        assert_eq!(elide("Vazirmatn", 5), "Vazi…");
        let long = "فونت‌خوب‌فارسی".repeat(4);
        let short = elide(&long, 10);
        assert!(short.ends_with('…'));
        assert_eq!(short.chars().count(), 10);
        assert_eq!(
            short,
            format!("{}…", long.chars().take(9).collect::<String>())
        );
    }

    #[test]
    fn first_action_in_a_frame_wins() {
        let mut out = PrefsOutcome::default();
        queue_action(&mut out, PrefsAction::ImportFont);
        queue_action(&mut out, PrefsAction::ResetDefaults);
        assert_eq!(out.action, Some(PrefsAction::ImportFont));
        let mut out = PrefsOutcome::default();
        queue_action(&mut out, PrefsAction::RemoveFont("vazir".into()));
        assert_eq!(out.action, Some(PrefsAction::RemoveFont("vazir".into())));
    }

    #[test]
    fn renders_every_theme_without_editing_settings_or_closing() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 800.0));
        let mut prefs = PrefsUi::new();
        let downloads = FontDownloads::new();
        for preset in ThemePreset::ALL {
            let mut s = AppSettings::default();
            s.theme = preset;
            if preset == ThemePreset::Custom {
                s.custom_theme = ThemeColors::preset(ThemePreset::DarkSepia);
                s.custom_theme.accent = [206, 96, 148];
                s.font
                    .custom
                    .push(test_font("vazirmatn_12345678", "Vazirmatn"));
                s.font.family = "custom:vazirmatn_12345678".into();
            }
            for pass in 0..2 {
                let before = s.clone();
                let colors = s.colors();
                let mut open = true;
                let status = match (preset, pass) {
                    (ThemePreset::Night, 0) => Some("Imported Vazirmatn."),
                    (ThemePreset::DarkSepia, 0) => Some("Could not import font: unsupported file."),
                    (_, 1) => Some("   "),
                    _ => None,
                };
                let mut outcome = PrefsOutcome::default();
                frame(&ctx, screen, |ctx| {
                    outcome = prefs.show(
                        ctx,
                        &mut open,
                        &mut s,
                        &colors,
                        "Vazirmatn",
                        Path::new(r"C:\Users\Example\AppData\Roaming\Ketab"),
                        &downloads,
                        status,
                    );
                });
                assert!(open, "{} closed the window", preset.label());
                assert!(
                    !outcome.changed,
                    "{}: rendering changed settings",
                    preset.label()
                );
                assert!(
                    !outcome.typography_changed,
                    "{}: rendering flagged typography",
                    preset.label()
                );
                assert!(
                    outcome.library_toggled.is_none(),
                    "{}: unexpected library toggle",
                    preset.label()
                );
                assert!(
                    outcome.action.is_none(),
                    "{}: unexpected action {:?}",
                    preset.label(),
                    outcome.action
                );
                assert_eq!(s, before, "{}: rendering mutated settings", preset.label());
            }
        }
        let rect = ctx
            .memory(|m| m.area_rect(egui::Id::new("Settings")))
            .expect("Settings window remembered");
        eprintln!("900x800 window rect: {rect:?}");
        assert!(
            rect.width() >= 430.0 && rect.width() <= 560.0,
            "unexpected window width: {rect:?}"
        );
        assert!(
            rect.height() <= 800.0,
            "window taller than screen: {rect:?}"
        );
    }

    #[test]
    fn fits_the_minimum_app_window_with_status_and_library_enabled() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(560.0, 420.0));
        let mut prefs = PrefsUi::new();
        let downloads = FontDownloads::new();
        let mut s = AppSettings {
            library_enabled: true,
            performance: PerformanceMode::LowMemory,
            ..Default::default()
        };
        s.font.custom.push(test_font("vazir_1234", "Vazirmatn"));
        s.font.family = "sans".into();
        let before = s.clone();
        let colors = s.colors();
        let mut open = true;
        for _ in 0..4 {
            let mut outcome = PrefsOutcome::default();
            frame(&ctx, screen, |ctx| {
                outcome = prefs.show(
                    ctx,
                    &mut open,
                    &mut s,
                    &colors,
                    "Sans Serif",
                    Path::new(r"C:\Users\Example\AppData\Roaming\Ketab"),
                    &downloads,
                    Some("Imported Vazirmatn."),
                );
            });
            assert!(open);
            assert!(!outcome.changed);
            assert!(outcome.typography_changed == false);
            assert!(outcome.action.is_none());
        }
        assert_eq!(s, before);
        let rect = ctx
            .memory(|m| m.area_rect(egui::Id::new("Settings")))
            .expect("Settings window remembered");
        eprintln!("560x420 window rect: {rect:?}");
        assert!(
            rect.width() >= 430.0,
            "window narrower than its minimum: {rect:?}"
        );
        assert!(
            rect.width() <= screen.width(),
            "window wider than the screen: {rect:?}"
        );
        assert!(
            rect.height() <= screen.height(),
            "window is taller than the 420 px screen: {rect:?}"
        );
        assert!(
            rect.top() >= 0.0 && rect.bottom() <= screen.height(),
            "window is off screen vertically: {rect:?}"
        );
    }

    #[test]
    fn settings_selector_lists_optional_fonts_and_selects_installed_or_requests_download() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 1000.0));
        let mut prefs = PrefsUi::new();
        let mut s = AppSettings::default();
        let mut open = true;
        let mut time = 10.0;
        let dir = TestDir::new("selector");
        let downloads = FontDownloads::new();
        install_fixture(dir.path(), "lora");
        for _ in 0..6 {
            let (outcome, _) = settings_frame(
                &ctx,
                screen,
                &mut time,
                &mut prefs,
                &mut s,
                &mut open,
                dir.path(),
                &downloads,
                vec![],
            );
            assert!(open);
            assert_eq!(
                outcome,
                PrefsOutcome::default(),
                "drawing Settings must not edit anything"
            );
        }
        let before = s.clone();
        // Scroll the Settings contents down to the Reading section.
        let pointer = screen.center();
        let _ = settings_frame(
            &ctx,
            screen,
            &mut time,
            &mut prefs,
            &mut s,
            &mut open,
            dir.path(),
            &downloads,
            vec![egui::Event::PointerMoved(pointer)],
        );
        for _ in 0..3 {
            let wheel = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -160.0),
                modifiers: egui::Modifiers::default(),
            };
            let _ = settings_frame(
                &ctx,
                screen,
                &mut time,
                &mut prefs,
                &mut s,
                &mut open,
                dir.path(),
                &downloads,
                vec![wheel],
            );
        }
        // Let egui's smooth-scroll animation finish so rows stay put between click frames.
        let mut settled = None;
        for _ in 0..50 {
            let (outcome, output) = settings_frame(
                &ctx,
                screen,
                &mut time,
                &mut prefs,
                &mut s,
                &mut open,
                dir.path(),
                &downloads,
                vec![],
            );
            assert_eq!(outcome, PrefsOutcome::default());
            settled = Some(output);
        }
        let settled = settled.unwrap();
        // Open the font-family drop-down from the selected generic family.
        let combo = text_rects(&settled, "Serif")
            .first()
            .expect("selected family painted in the combo")
            .center();
        let (outcome, _) = click_settings(
            &ctx,
            screen,
            &mut time,
            &mut prefs,
            &mut s,
            &mut open,
            dir.path(),
            &downloads,
            combo,
        );
        assert!(open && outcome == PrefsOutcome::default());
        let (_, menu) = settings_frame(
            &ctx,
            screen,
            &mut time,
            &mut prefs,
            &mut s,
            &mut open,
            dir.path(),
            &downloads,
            vec![],
        );
        let painted = painted_text(&menu);
        for wanted in [
            "Sans Serif",
            "Monospace",
            "Optional reading fonts",
            "Lora",
            "Literata — download",
            "EB Garamond — download",
            "Merriweather — download",
            "Inter — download",
            "Open Sans — download",
            "Atkinson Hyperlegible — download",
        ] {
            assert!(
                text_rects(&menu, wanted).len() >= 1,
                "{wanted:?} should be painted in the Settings font menu:\n{painted}"
            );
        }
        // Installed Lora works like any other family and is selected immediately.
        // The catalogue behind the popup can also paint the word "Lora"; the
        // foreground drop-down is painted last, so take the last match.
        let lora = *text_rects(&menu, "Lora").last().expect("Lora menu item");
        let lora = lora.center();
        let (outcome, _) = click_settings(
            &ctx,
            screen,
            &mut time,
            &mut prefs,
            &mut s,
            &mut open,
            dir.path(),
            &downloads,
            lora,
        );
        assert!(open, "Settings stays open after choosing a downloaded font");
        assert!(outcome.changed && outcome.typography_changed);
        assert_eq!(outcome.action, None);
        assert_eq!(s.font.family, "lora");
        assert_eq!(
            s.font.custom, before.font.custom,
            "choosing an optional font never touches imported fonts"
        );
        let mut after = None;
        for _ in 0..4 {
            let (outcome, output) = settings_frame(
                &ctx,
                screen,
                &mut time,
                &mut prefs,
                &mut s,
                &mut open,
                dir.path(),
                &downloads,
                vec![],
            );
            assert_eq!(outcome, PrefsOutcome::default());
            after = Some(output);
        }
        let after = after.unwrap();
        assert!(
            !ctx.memory(|memory| memory.any_popup_open()),
            "the font drop-down closes after choosing Lora"
        );
        assert!(
            text_rects(&after, "Lora").len() >= 1,
            "the combo shows the chosen optional family"
        );
        let painted = painted_text(&after);
        assert!(
            painted.contains("Downloaded to your Ketab data folder; works offline."),
            "caption should explain local offline availability:\n{painted}"
        );
        assert!(painted.contains("Contemporary serif with calligraphic warmth"));

        // Choosing an uninstalled family from the drop-down never changes the
        // current font by itself; it asks the app to download and select it later.
        let before_request = s.clone();
        let combo = text_rects(&after, "Lora")
            .first()
            .expect("combo shows Lora")
            .center();
        let _ = click_settings(
            &ctx,
            screen,
            &mut time,
            &mut prefs,
            &mut s,
            &mut open,
            dir.path(),
            &downloads,
            combo,
        );
        let (_, menu) = settings_frame(
            &ctx,
            screen,
            &mut time,
            &mut prefs,
            &mut s,
            &mut open,
            dir.path(),
            &downloads,
            vec![],
        );
        let literata = text_rects(&menu, "Literata — download")
            .first()
            .expect("Literata download row")
            .center();
        let (outcome, _) = click_settings(
            &ctx,
            screen,
            &mut time,
            &mut prefs,
            &mut s,
            &mut open,
            dir.path(),
            &downloads,
            literata,
        );
        assert!(open);
        assert!(
            !outcome.changed && !outcome.typography_changed,
            "requesting a download is not a typography edit"
        );
        assert_eq!(
            outcome.action,
            Some(PrefsAction::SelectOptionalFont("literata".into()))
        );
        assert_eq!(s.font.family, before_request.font.family);
        assert_eq!(s, before_request);
    }

    #[test]
    fn settings_catalogue_shows_installed_downloading_and_not_downloaded_states() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 1000.0));
        let mut prefs = PrefsUi::new();
        let mut s = AppSettings {
            font: crate::settings::FontSettings {
                family: "lora".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut open = true;
        let mut time = 10.0;
        let dir = TestDir::new("catalogue");
        let mut downloads = FontDownloads::new();
        install_fixture(dir.path(), "lora");
        let literata = crate::fonts::optional("literata").unwrap();
        downloads.debug_set_progress(
            "literata",
            literata.download_bytes as u64 / 2,
            literata.download_bytes as u64,
        );
        for _ in 0..4 {
            let _ = settings_frame(
                &ctx,
                screen,
                &mut time,
                &mut prefs,
                &mut s,
                &mut open,
                dir.path(),
                &downloads,
                vec![],
            );
        }
        // Scroll down into the optional-font catalogue at the end of Reading.
        let pointer = screen.center();
        let _ = settings_frame(
            &ctx,
            screen,
            &mut time,
            &mut prefs,
            &mut s,
            &mut open,
            dir.path(),
            &downloads,
            vec![egui::Event::PointerMoved(pointer)],
        );
        for _ in 0..6 {
            let wheel = egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -150.0),
                modifiers: egui::Modifiers::default(),
            };
            let _ = settings_frame(
                &ctx,
                screen,
                &mut time,
                &mut prefs,
                &mut s,
                &mut open,
                dir.path(),
                &downloads,
                vec![wheel],
            );
        }
        let mut settled = None;
        for _ in 0..60 {
            let (outcome, output) = settings_frame(
                &ctx,
                screen,
                &mut time,
                &mut prefs,
                &mut s,
                &mut open,
                dir.path(),
                &downloads,
                vec![],
            );
            assert!(open && outcome == PrefsOutcome::default());
            settled = Some(output);
        }
        let settled = settled.unwrap();
        let painted = painted_text(&settled);
        for wanted in [
            "Optional reading fonts",
            "Downloading… 50%",
            "Literata",
            "Installed",
            "Not downloaded",
            "Download",
            "Remove",
        ] {
            assert!(
                text_rects(&settled, wanted).len() >= 1,
                "{wanted:?} should be painted in the optional-font catalogue:\n{painted}"
            );
        }
        for text in [
            "Free, open-source reading fonts you can download once and then use offline.",
            "Serif · 402 KB · in use",
            "Serif · 565 KB",
            "1.2 MB",
            "Graceful old-style Garamond revival",
            "Sturdy screen serif with a generous x-height",
            "High-clarity sans built for low-vision readers",
        ] {
            assert!(
                painted.contains(text),
                "catalogue should show {text:?}:\n{painted}"
            );
        }
        let not_downloaded = text_rects(&settled, "Not downloaded").len();
        assert_eq!(
            not_downloaded, 5,
            "Lora installed, Literata downloading, five other families not downloaded"
        );
        // The app receives actions instead of the UI mutating files or settings.
        let before = s.clone();
        let remove = text_rects(&settled, "Remove")
            .first()
            .expect("Remove button")
            .center();
        let (outcome, _) = click_settings(
            &ctx,
            screen,
            &mut time,
            &mut prefs,
            &mut s,
            &mut open,
            dir.path(),
            &downloads,
            remove,
        );
        assert_eq!(
            outcome.action,
            Some(PrefsAction::RemoveOptionalFont("lora".into()))
        );
        assert_eq!(
            outcome,
            PrefsOutcome {
                action: Some(PrefsAction::RemoveOptionalFont("lora".into())),
                ..Default::default()
            }
        );
        assert_eq!(s, before, "clicking Remove must not edit settings directly");
        let (_, again) = settings_frame(
            &ctx,
            screen,
            &mut time,
            &mut prefs,
            &mut s,
            &mut open,
            dir.path(),
            &downloads,
            vec![],
        );
        // Lora is installed (Remove), Literata is downloading (no button), so
        // the first Download button belongs to EB Garamond.
        let download = text_rects(&again, "Download")
            .first()
            .expect("Download button")
            .center();
        let (outcome, _) = click_settings(
            &ctx,
            screen,
            &mut time,
            &mut prefs,
            &mut s,
            &mut open,
            dir.path(),
            &downloads,
            download,
        );
        assert_eq!(
            outcome.action,
            Some(PrefsAction::DownloadOptionalFont("eb-garamond".into()))
        );
        assert_eq!(
            outcome,
            PrefsOutcome {
                action: Some(PrefsAction::DownloadOptionalFont("eb-garamond".into())),
                ..Default::default()
            }
        );
        assert_eq!(
            s, before,
            "clicking Download must not edit settings directly"
        );
    }
}
