//! The themed "Shortcuts & Help" reference card.
//!
//! [`show_help_window`] opens a compact, self-contained window: a styled header
//! with the Ketab help glyph and a close button, grouped cards of shortcuts
//! rendered as tactile keycap chips, mouse gestures and toolbar-button pills,
//! and a small local-first footer. Every colour is derived from
//! [`ThemeColors`], so the card follows Day, Night, both sepia palettes and
//! custom themes.
//!
//! The card is responsive:
//! * wide windows get two balanced columns of section cards;
//! * narrower windows stack the same cards in reading order;
//! * when even the stacked cards are taller than the window (for example the
//!   app's 560 x 420 minimum size), the card body becomes scrollable while the
//!   header, footer and window frame stay pinned inside the viewport.
//!
//! Shortcut rows are plain data ([`SECTIONS`]); [`Shortcut`] pairs the chips
//! shown on the right with the action wording on the left. Keep this table in
//! sync with `handle_keys` and the pointer handlers in `app.rs`.

use crate::theme::{mix_rgb, relative_luminance, ThemeColors};
use crate::ui_kit::{self, Icon};
use eframe::egui::{
    self, vec2, Align, Align2, Color32, CornerRadius, FontId, Frame, Id, Layout, Margin, Painter,
    Pos2, Rect, ScrollArea, Sense, Shadow, Stroke, StrokeKind, Ui, Vec2,
};

const WINDOW_TITLE: &str = "Shortcuts & Help";
const WINDOW_ID: &str = "ketab-help-window";
const SCROLL_ID: &str = "ketab-help-scroll";
const OPEN_STATE_ID: &str = "ketab-help-open-state";

/// Widest the card ever gets on normal desktop windows.
const MAX_OUTER_WIDTH: f32 = 900.0;
/// Outer width from which two columns are comfortable for the widest row.
const TWO_COLUMN_MIN_OUTER: f32 = 840.0;
/// Single-column cards stay readable instead of stretching across wide windows.
const SINGLE_COLUMN_MAX_OUTER: f32 = 640.0;
/// Screen margin around the card.
const MARGIN_WIDE: f32 = 12.0;
const MARGIN_COMPACT: f32 = 8.0;
/// Frame padding around the card content.
const PAD_X_WIDE: f32 = 20.0;
const PAD_Y_WIDE: f32 = 14.0;
const PAD_X_COMPACT: f32 = 16.0;
const PAD_Y_COMPACT: f32 = 11.0;
/// Vertical rhythm of header, body and footer. The header's natural height is
/// 42 pt (the help tile); the other constants reserve room when the body
/// viewport is budgeted.
const HEADER_HEIGHT: f32 = 42.0;
const HEADER_GAP: f32 = 9.0;
const FOOTER_HEIGHT: f32 = 24.0;
const FOOTER_GAP: f32 = 6.0;
const MIN_BODY_HEIGHT: f32 = 96.0;
/// Gap between cards in a column.
const CARD_GAP: f32 = 8.0;
/// Card frame metrics.
const CARD_PAD_X: f32 = 13.0;
const CARD_PAD_TOP: f32 = 9.0;
const CARD_PAD_BOTTOM: f32 = 8.0;
const CARD_RADIUS: u8 = 13;
const SECTION_ICON_TILE: f32 = 22.0;
const SECTION_HEADER_HEIGHT: f32 = 22.0;
const SECTION_RULE_GAP: f32 = 6.0;
const SECTION_ICON_INSET: f32 = 4.5;

/// Keycap metrics.
const KEY_FONT_SIZE: f32 = 11.5;
const KEY_HEIGHT: f32 = 20.0;
const KEY_LIP: f32 = 1.25;
const KEY_PAD_X: f32 = 7.0;
const KEY_MIN_WIDTH: f32 = 21.0;
const KEY_RADIUS: u8 = 6;
/// Horizontal gap between chips and connectors (`+`, `/`).
const CHIP_GAP: f32 = 3.0;
/// Extra breathing room between the action label and its shortcut cluster.
const CLUSTER_GAP: f32 = 9.0;
/// Minimum width the action label needs beside a cluster before the row
/// stacks the cluster below the action (defensive fallback for tiny widths).
const MIN_INLINE_ACTION_WIDTH: f32 = 62.0;
/// Even a stacked cluster is wrapped right-aligned within this inset from the
/// card edge, so it can never paint outside the card.
const STACK_CLUSTER_INSET: f32 = 6.0;
/// Shortcut row metrics.
const ROW_PAD_X: f32 = 6.0;
const ROW_PAD_Y: f32 = 2.5;
const ACTION_FONT_SIZE: f32 = 12.5;
const TIP_FONT_SIZE: f32 = 10.5;

// ---------------------------------------------------------------------------
// Content model
// ---------------------------------------------------------------------------

/// Small mouse illustrations available to a shortcut row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MouseGlyph {
    /// Mouse with the wheel highlighted (wheel / Ctrl+wheel).
    Wheel,
    /// Mouse with the left button highlighted (drag / Ctrl+drag / selection).
    LeftDrag,
    /// Mouse with the left button highlighted twice (double-click).
    DoubleClick,
    /// Mouse with the right button highlighted (selection context menu).
    RightClick,
}

/// One painted element of a shortcut cluster, in reading order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Chip {
    /// A physical keyboard keycap, e.g. `Ctrl`, `F`, `Space`.
    Key(&'static str),
    /// A mouse gesture chip with a small vector mouse and a label.
    Mouse(MouseGlyph, &'static str),
    /// A toolbar-button pill showing the real Ketab icon and its label.
    Button(Icon, &'static str),
    /// Combination separator: hold these together.
    Plus,
    /// Alternative separator: either of these works.
    Slash,
}

/// One action and the keys/gestures that trigger it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shortcut {
    keys: &'static [Chip],
    what: &'static str,
}

/// The small roundel glyph painted at the left of a section title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SectionIcon {
    Builtin(Icon),
    Zoom,
    Mouse,
    Select,
}

/// One themed card of related shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Section {
    icon: SectionIcon,
    title: &'static str,
    rows: &'static [Shortcut],
    tip: Option<&'static str>,
}

// Shortcut clusters are written with the symbols the card itself explains:
// `+` joins keys held together, `/` offers alternatives in reading order.

const READING: Section = Section {
    icon: SectionIcon::Builtin(Icon::Book),
    title: "Reading & pages",
    tip: None,
    rows: &[
        Shortcut {
            keys: &[Chip::Key("Left"), Chip::Slash, Chip::Key("Right")],
            what: "Previous / next page",
        },
        Shortcut {
            keys: &[Chip::Key("Up"), Chip::Slash, Chip::Key("Down")],
            what: "Scroll text in Scroll & Flow",
        },
        Shortcut {
            keys: &[
                Chip::Key("PgUp"),
                Chip::Slash,
                Chip::Key("PgDn"),
                Chip::Slash,
                Chip::Key("Space"),
            ],
            what: "Scroll or turn pages",
        },
        Shortcut {
            keys: &[Chip::Key("Home"), Chip::Slash, Chip::Key("End")],
            what: "First / last page",
        },
        Shortcut {
            keys: &[Chip::Key("C")],
            what: "Toggle Single page / Scroll",
        },
    ],
};

const MOUSE_GESTURES: Section = Section {
    icon: SectionIcon::Mouse,
    title: "Mouse & gestures",
    tip: None,
    rows: &[
        Shortcut {
            keys: &[Chip::Mouse(MouseGlyph::Wheel, "Wheel")],
            what: "Zoom in Single & Multi; scroll in Scroll & Flow",
        },
        Shortcut {
            keys: &[
                Chip::Key("Ctrl"),
                Chip::Plus,
                Chip::Mouse(MouseGlyph::Wheel, "Wheel"),
            ],
            what: "Zoom in Scroll & Flow without losing your place",
        },
        Shortcut {
            keys: &[
                Chip::Key("Shift"),
                Chip::Plus,
                Chip::Mouse(MouseGlyph::Wheel, "Wheel"),
            ],
            what: "Pan sideways in Flow when zoomed",
        },
        Shortcut {
            keys: &[Chip::Mouse(MouseGlyph::DoubleClick, "Double-click")],
            what: "Reset zoom on the reading surface; in Scroll your place stays put",
        },
    ],
};

const SELECT_COPY_HIGHLIGHT: Section = Section {
    icon: SectionIcon::Select,
    title: "Select, copy & highlight",
    tip: Some("Pick a preset swatch, or mix a custom shade and click Highlight."),
    rows: &[
        Shortcut {
            keys: &[Chip::Mouse(MouseGlyph::LeftDrag, "Drag")],
            what: "Select text; drag moves image-only pages",
        },
        Shortcut {
            keys: &[
                Chip::Key("Ctrl"),
                Chip::Plus,
                Chip::Mouse(MouseGlyph::LeftDrag, "Drag"),
            ],
            what: "Pan temporarily while in Select mode",
        },
        Shortcut {
            keys: &[Chip::Key("P")],
            what: "Toggle Pan mode (like the toolbar's Pan button)",
        },
        Shortcut {
            keys: &[Chip::Key("Ctrl"), Chip::Plus, Chip::Key("C")],
            what: "Copy the selected text",
        },
        Shortcut {
            keys: &[Chip::Key("H")],
            what: "Toggle the toolbar's Highlighter palette",
        },
        Shortcut {
            keys: &[Chip::Mouse(MouseGlyph::RightClick, "Right-click")],
            what: "Copy or Highlight; on a highlight: recolour or remove",
        },
        Shortcut {
            keys: &[Chip::Key("Esc")],
            what: "Clear the selection (when no dialog is open)",
        },
    ],
};

const ZOOM_AND_FIT: Section = Section {
    icon: SectionIcon::Zoom,
    title: "Zoom & fit",
    tip: Some("Tip: click the toolbar percentage to type a zoom."),
    rows: &[
        Shortcut {
            keys: &[Chip::Key("+"), Chip::Slash, Chip::Key("-")],
            what: "Zoom in / out",
        },
        Shortcut {
            keys: &[Chip::Key("0"), Chip::Slash, Chip::Key("R")],
            what: "Reset zoom to fit",
        },
        Shortcut {
            keys: &[Chip::Key("1")],
            what: "Zoom to 100%",
        },
        Shortcut {
            keys: &[Chip::Key("F"), Chip::Slash, Chip::Key("W")],
            what: "Fit page / fit width",
        },
    ],
};

const FIND_AND_PANELS: Section = Section {
    icon: SectionIcon::Builtin(Icon::Search),
    title: "Find & panels",
    tip: None,
    rows: &[
        Shortcut {
            keys: &[Chip::Key("Ctrl"), Chip::Plus, Chip::Key("F")],
            what: "Find in the document",
        },
        Shortcut {
            keys: &[Chip::Key("Enter"), Chip::Slash, Chip::Key("F3")],
            what: "Next match",
        },
        Shortcut {
            keys: &[
                Chip::Key("Shift"),
                Chip::Plus,
                Chip::Key("Enter"),
                Chip::Slash,
                Chip::Key("Shift"),
                Chip::Plus,
                Chip::Key("F3"),
            ],
            what: "Previous match",
        },
        Shortcut {
            keys: &[
                Chip::Button(Icon::Contents, "Contents"),
                Chip::Slash,
                Chip::Button(Icon::Notes, "Notes"),
                Chip::Slash,
                Chip::Button(Icon::Bookmarks, "Bookmarks"),
            ],
            what: "Open the sidebar tabs",
        },
        Shortcut {
            keys: &[Chip::Button(Icon::Scrubber, "Scrubber")],
            what: "Toggle the scrubber; drag its thumb to jump",
        },
    ],
};

const FILES_AND_WINDOW: Section = Section {
    icon: SectionIcon::Builtin(Icon::Folder),
    title: "Files & window",
    tip: Some("Drop a book or image anywhere on the window to open it."),
    rows: &[
        Shortcut {
            keys: &[
                Chip::Key("O"),
                Chip::Slash,
                Chip::Key("Ctrl"),
                Chip::Plus,
                Chip::Key("O"),
            ],
            what: "Open a book",
        },
        Shortcut {
            keys: &[Chip::Key("Ctrl"), Chip::Plus, Chip::Key(",")],
            what: "Open Settings",
        },
        Shortcut {
            keys: &[Chip::Key("F11")],
            what: "Toggle fullscreen",
        },
        Shortcut {
            keys: &[Chip::Key("Esc")],
            what: "Close dialogs & search; leave fullscreen",
        },
        Shortcut {
            keys: &[Chip::Button(Icon::CollapseUp, "Collapse")],
            what: "Hide the toolbar; Esc or the floating button restores it",
        },
        Shortcut {
            keys: &[Chip::Button(Icon::Library, "Library")],
            what: "Open your local library",
        },
    ],
};

/// Every section, in the order used when the card stacks into one column.
const SECTIONS: [Section; 6] = [
    READING,
    MOUSE_GESTURES,
    SELECT_COPY_HIGHLIGHT,
    ZOOM_AND_FIT,
    FIND_AND_PANELS,
    FILES_AND_WINDOW,
];

/// Indices into [`SECTIONS`] shown in the left column of the two-column card.
const LEFT_COLUMN: &[usize] = &[0, 3, 2];
/// Indices into [`SECTIONS`] shown in the right column of the two-column card.
const RIGHT_COLUMN: &[usize] = &[1, 4, 5];

// ---------------------------------------------------------------------------
// Responsive geometry
// ---------------------------------------------------------------------------

/// Geometry derived from the screen rectangle for one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct HelpLayout {
    /// Empty screen margin kept outside the card.
    margin: f32,
    /// Outer card width (frame included).
    outer_width: f32,
    /// Height budget for the window frame, including outer margin.
    max_outer_height: f32,
    /// Frame padding.
    pad_x: f32,
    pad_y: f32,
    /// Content width inside the frame padding.
    inner_width: f32,
    /// 2 on wide screens, 1 when narrow.
    columns: usize,
    /// Available height for the scrollable card body.
    body_max_height: f32,
    /// Whether this is a small (compact) window.
    compact: bool,
}

impl HelpLayout {
    fn for_screen(screen: Rect) -> Self {
        let compact = screen.width() < 720.0 || screen.height() < 560.0;
        let margin = if compact { MARGIN_COMPACT } else { MARGIN_WIDE };
        let avail_w = (screen.width() - 2.0 * margin).max(280.0);
        let avail_h = (screen.height() - 2.0 * margin).max(200.0);
        let pad_x = if compact { PAD_X_COMPACT } else { PAD_X_WIDE };
        let pad_y = if compact { PAD_Y_COMPACT } else { PAD_Y_WIDE };
        let wide = avail_w >= TWO_COLUMN_MIN_OUTER;
        let outer_width = if wide {
            avail_w.min(MAX_OUTER_WIDTH)
        } else {
            avail_w.min(SINGLE_COLUMN_MAX_OUTER)
        };
        let inner_width = (outer_width - 2.0 * pad_x).max(140.0);
        let body_max_height =
            (avail_h - 2.0 * pad_y - HEADER_HEIGHT - HEADER_GAP - FOOTER_HEIGHT - FOOTER_GAP)
                .max(MIN_BODY_HEIGHT);
        Self {
            margin,
            outer_width,
            max_outer_height: avail_h,
            pad_x,
            pad_y,
            inner_width,
            columns: if wide { 2 } else { 1 },
            body_max_height,
            compact,
        }
    }
}

/// Layout diagnostics for one rendered frame, returned by [`show_impl`] so
/// headless tests can assert scrolling and fit without inspecting private
/// egui memory.
#[derive(Clone, Copy, Debug, PartialEq)]
struct HelpFrameReport {
    window_rect: Rect,
    columns: usize,
    /// Height budget the body ScrollArea may use; when the natural content is
    /// taller than this the window shows a scroll bar instead of growing.
    body_budget_height: f32,
    body_content_height: f32,
    body_scroll_offset: f32,
    close_clicked: bool,
}

impl HelpFrameReport {
    #[cfg(test)]
    fn scrollable(&self) -> bool {
        self.body_content_height > self.body_budget_height + 0.5
    }
}

// ---------------------------------------------------------------------------
// Colour helpers
// ---------------------------------------------------------------------------

#[inline]
fn rgb(rgb: [u8; 3]) -> Color32 {
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

/// Ink for glyphs painted on an accent fill, choosing black or white for the
/// stronger WCAG contrast (same threshold as `ui_kit`).
fn accent_ink(accent: [u8; 3]) -> Color32 {
    if relative_luminance(accent) >= 0.1791 {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

/// The palette derived from the active theme for the whole card.
#[derive(Clone, Copy)]
struct Palette {
    dark: bool,
    window_bg: Color32,
    card_bg: Color32,
    text: Color32,
    muted: Color32,
    accent: Color32,
    accent_soft: Color32,
    on_accent: Color32,
}

impl Palette {
    fn from_theme(colors: &ThemeColors) -> Self {
        let dark = colors.is_dark();
        Self {
            dark,
            window_bg: rgb(mix_rgb(colors.chrome, colors.app_bg, 0.35)),
            card_bg: rgb(mix_rgb(colors.card, colors.chrome, 0.18)),
            text: rgb(colors.text),
            muted: rgb(colors.muted),
            accent: rgb(colors.accent),
            accent_soft: rgb(mix_rgb(
                colors.card,
                colors.accent,
                if dark { 0.24 } else { 0.15 },
            )),
            on_accent: accent_ink(colors.accent),
        }
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Shows the Shortcuts & Help card while `*open` is true.
///
/// Clicking the custom close button sets `*open` to false. Escape handling and
/// the dimmer over the rest of the window remain owned by `app.rs`, which calls
/// this as `crate::help_ui::show_help_window(ctx, &mut self.show_help, &colors)`.
pub fn show_help_window(ctx: &egui::Context, open: &mut bool, colors: &ThemeColors) {
    if !*open {
        return;
    }
    if let Some(report) = show_impl(ctx, open, colors) {
        if report.close_clicked {
            *open = false;
        }
    }
}

fn show_impl(
    ctx: &egui::Context,
    open: &mut bool,
    colors: &ThemeColors,
) -> Option<HelpFrameReport> {
    // Each fresh opening gets its own egui window/scroll state, so reopening
    // the card starts at the top and lays out against the current screen size
    // instead of inheriting a height budget or scroll offset from last time.
    let generation = ctx.data_mut(|data| {
        let state = data.get_temp_mut_or_insert_with(Id::new(OPEN_STATE_ID), || (false, 0u64));
        if *open {
            if !state.0 {
                state.1 = state.1.wrapping_add(1);
            }
            state.0 = true;
        } else {
            state.0 = false;
        }
        state.1
    });
    if !*open {
        return None;
    }
    let screen = ctx.screen_rect();
    let layout = HelpLayout::for_screen(screen);
    let palette = Palette::from_theme(colors);
    let frame = Frame::NONE
        .fill(palette.window_bg)
        .stroke(Stroke::new(
            1.0_f32,
            ThemeColors::with_alpha(colors.muted, 72),
        ))
        .corner_radius(CornerRadius::same(18))
        .shadow(Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(if palette.dark { 150 } else { 52 }),
        })
        .inner_margin(Margin::symmetric(
            layout.pad_x.round() as i8,
            layout.pad_y.round() as i8,
        ));

    let mut close_clicked = false;
    let mut inner_report: Option<(f32, f32, f32)> = None;
    let window_id = Id::new((
        WINDOW_ID,
        generation,
        layout.columns,
        layout.outer_width.round() as i32,
        layout.max_outer_height.round() as i32,
    ));
    let scroll_id = Id::new((SCROLL_ID, generation));

    let window = egui::Window::new(WINDOW_TITLE)
        .id(window_id)
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .movable(false)
        .order(egui::Order::Foreground)
        .constrain_to(screen)
        // egui caps a ScrollArea at the window's initial inner size. Seed the
        // window with the full available height; the auto-shrinking body then
        // collapses the window onto the content when everything fits, and
        // keeps the pinned header/footer height when the body has to scroll.
        .default_size(Vec2::new(layout.outer_width, layout.max_outer_height))
        .max_height(layout.max_outer_height)
        .frame(frame)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_min_width(layout.inner_width);
            ui.set_max_width(layout.inner_width);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);

            close_clicked = header(ui, colors, &palette);
            ui.add_space(HEADER_GAP);

            let scroll = styles_scroll(ui, &palette);
            ui.spacing_mut().scroll = scroll;
            let output = ScrollArea::vertical()
                .id_salt(scroll_id)
                .max_height(layout.body_max_height)
                .auto_shrink([false, true])
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    body(ui, colors, &palette, layout);
                });
            inner_report = Some((
                output.inner_rect.height(),
                output.content_size.y,
                output.state.offset.y,
            ));

            ui.add_space(FOOTER_GAP);
            footer(ui, colors, &palette, layout);
        });

    let report = window.map(|window| {
        let (viewport_h, content_h, offset) = inner_report.unwrap_or((0.0, 0.0, 0.0));
        HelpFrameReport {
            window_rect: window.response.rect,
            columns: layout.columns,
            body_budget_height: viewport_h,
            body_content_height: content_h,
            body_scroll_offset: offset,
            close_clicked,
        }
    });
    report
}

/// Floating scroll bar styled with the active accent (the ScrollArea reads its
/// handle colour from `widgets.*.fg_stroke` when `foreground_color` is set).
fn styles_scroll(ui: &mut Ui, palette: &Palette) -> egui::style::ScrollStyle {
    let mut scroll = egui::style::ScrollStyle::floating();
    scroll.bar_width = 6.0;
    scroll.floating_width = 4.0;
    scroll.floating_allocated_width = 9.0;
    scroll.dormant_handle_opacity = 0.55;
    scroll.active_handle_opacity = 0.85;
    scroll.interact_handle_opacity = 1.0;
    scroll.dormant_background_opacity = 0.0;
    scroll.active_background_opacity = 0.0;
    scroll.interact_background_opacity = 0.10;
    let visuals = ui.visuals_mut();
    visuals.widgets.inactive.fg_stroke.color = palette.accent.gamma_multiply(0.70);
    visuals.widgets.hovered.fg_stroke.color = palette.accent;
    visuals.widgets.active.fg_stroke.color = palette.accent;
    visuals.extreme_bg_color = palette.window_bg;
    scroll
}

// ---------------------------------------------------------------------------
// Header
// ---------------------------------------------------------------------------

/// Paints the header row and returns true when the close button was clicked.
fn header(ui: &mut Ui, colors: &ThemeColors, palette: &Palette) -> bool {
    let mut close_clicked = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let (tile, _) = ui.allocate_exact_size(Vec2::splat(42.0), Sense::hover());
        paint_help_tile(ui.painter(), tile, colors, palette);
        ui.add_space(12.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.add(
                egui::Label::new(
                    egui::RichText::new("Shortcuts & Help")
                        .color(palette.text)
                        .size(21.0)
                        .strong(),
                )
                .selectable(false),
            );
            ui.add(
                egui::Label::new(
                    egui::RichText::new("Every key and gesture at a glance.")
                        .color(palette.muted)
                        .size(12.0),
                )
                .selectable(false),
            );
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if ui_kit::icon_button(ui, Icon::Close, "Close help (Esc)", false, true, colors)
                .clicked()
            {
                close_clicked = true;
            }
            ui.add_space(7.0);
            let (esc_rect, _) = ui.allocate_exact_size(Vec2::new(34.0, KEY_HEIGHT), Sense::hover());
            paint_keycap(ui.painter(), esc_rect, "Esc", colors, palette, true, false);
        });
    });
    close_clicked
}

fn paint_help_tile(painter: &Painter, rect: Rect, colors: &ThemeColors, palette: &Palette) {
    let radius = CornerRadius::same(12);
    painter.rect_filled(
        rect.translate(vec2(0.0, 1.5)),
        radius,
        Color32::from_black_alpha(if palette.dark { 70 } else { 36 }),
    );
    painter.rect_filled(rect, radius, palette.accent);
    // Soft top gloss.
    let gloss = Rect::from_min_max(
        rect.min + vec2(2.0, 1.5),
        Pos2::new(rect.max.x - 2.0, rect.min.y + 19.0),
    );
    painter.rect_filled(
        gloss,
        CornerRadius {
            nw: 10,
            ne: 10,
            sw: 0,
            se: 0,
        },
        Color32::from_white_alpha(26),
    );
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, rgb(mix_rgb(colors.accent, [0, 0, 0], 0.22))),
        StrokeKind::Inside,
    );
    let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(25.0));
    ui_kit::paint_icon(painter, icon_rect, Icon::Help, palette.on_accent, 1.75);
}

// ---------------------------------------------------------------------------
// Body: responsive columns of cards
// ---------------------------------------------------------------------------

fn body(ui: &mut Ui, colors: &ThemeColors, palette: &Palette, layout: HelpLayout) {
    if layout.columns == 2 {
        ui.spacing_mut().item_spacing = vec2(12.0, 0.0);
        ui.columns(2, |columns| {
            for &index in LEFT_COLUMN {
                if let Some(section) = SECTIONS.get(index) {
                    card(&mut columns[0], colors, palette, section);
                    columns[0].add_space(CARD_GAP);
                }
            }
            for &index in RIGHT_COLUMN {
                if let Some(section) = SECTIONS.get(index) {
                    card(&mut columns[1], colors, palette, section);
                    columns[1].add_space(CARD_GAP);
                }
            }
        });
    } else {
        for section in &SECTIONS {
            card(ui, colors, palette, section);
            ui.add_space(CARD_GAP);
        }
    }
}

fn card(ui: &mut Ui, colors: &ThemeColors, palette: &Palette, section: &Section) {
    let frame = Frame::NONE
        .fill(palette.card_bg)
        .stroke(Stroke::new(
            1.0_f32,
            ThemeColors::with_alpha(colors.muted, if palette.dark { 58 } else { 44 }),
        ))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .inner_margin(Margin {
            left: CARD_PAD_X.round() as i8,
            right: CARD_PAD_X.round() as i8,
            top: CARD_PAD_TOP.round() as i8,
            bottom: CARD_PAD_BOTTOM.round() as i8,
        });
    frame.show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        let width = ui.available_width();
        section_header(ui, colors, palette, section, width);
        ui.add_space(SECTION_RULE_GAP);
        for shortcut in section.rows {
            shortcut_row(ui, colors, palette, shortcut);
        }
        if let Some(tip) = section.tip {
            ui.add_space(3.0);
            tip_callout(ui, colors, palette, tip);
        }
    });
}

fn section_header(
    ui: &mut Ui,
    colors: &ThemeColors,
    palette: &Palette,
    section: &Section,
    width: f32,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, SECTION_HEADER_HEIGHT), Sense::hover());
    let painter = ui.painter();
    let tile = Rect::from_min_size(
        Pos2::new(rect.left(), rect.center().y - SECTION_ICON_TILE * 0.5),
        Vec2::splat(SECTION_ICON_TILE),
    );
    let tile_radius = CornerRadius::same(7);
    painter.rect_filled(tile, tile_radius, palette.accent_soft);
    painter.rect_stroke(
        tile,
        tile_radius,
        Stroke::new(
            1.0_f32,
            ThemeColors::with_alpha(colors.accent, if palette.dark { 90 } else { 66 }),
        ),
        StrokeKind::Inside,
    );
    paint_section_icon(
        painter,
        tile.shrink(SECTION_ICON_INSET),
        section.icon,
        palette.accent,
    );
    let title = painter.layout_no_wrap(
        section.title.to_owned(),
        FontId::proportional(13.5),
        Color32::PLACEHOLDER,
    );
    let title_pos = Pos2::new(tile.right() + 8.0, rect.center().y - title.size().y * 0.5);
    painter.galley(title_pos, title, palette.text);
    // A short accent tick on the far right balances the header line.
    let tick_w = 14.0;
    let tick = Rect::from_min_size(
        Pos2::new(rect.right() - tick_w, rect.center().y - 0.75),
        Vec2::new(tick_w, 1.5),
    );
    painter.rect_filled(
        tick,
        CornerRadius::same(1),
        ThemeColors::with_alpha(colors.accent, 90),
    );
}

fn tip_callout(ui: &mut Ui, colors: &ThemeColors, palette: &Palette, tip: &str) {
    let width = ui.available_width();
    let painter = ui.painter();
    let text_w = (width - 2.0 * 8.0 - 11.0).max(40.0);
    let galley = painter.layout(
        tip.to_owned(),
        FontId::proportional(TIP_FONT_SIZE),
        Color32::PLACEHOLDER,
        text_w,
    );
    let height = galley.size().y + 10.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let painter = ui.painter();
    let fill = rgb(mix_rgb(
        mix_rgb(colors.card, colors.chrome, 0.18),
        colors.accent,
        if palette.dark { 0.10 } else { 0.065 },
    ));
    painter.rect_filled(rect, CornerRadius::same(7), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(7),
        Stroke::new(1.0_f32, ThemeColors::with_alpha(colors.accent, 38)),
        StrokeKind::Inside,
    );
    let dot = Pos2::new(rect.left() + 12.0, rect.center().y);
    painter.circle_filled(dot, 2.4, palette.accent);
    let ink = rgb(mix_rgb(colors.text, colors.muted, 0.45));
    painter.galley(
        Pos2::new(
            rect.left() + 8.0 + 11.0,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        ink,
    );
}

// ---------------------------------------------------------------------------
// Shortcut rows
// ---------------------------------------------------------------------------

fn shortcut_row(ui: &mut Ui, colors: &ThemeColors, palette: &Palette, shortcut: &Shortcut) {
    let width = ui.available_width();
    let inner_w = (width - 2.0 * ROW_PAD_X).max(40.0);
    let (cluster_w, _) = measure_chips(ui.painter(), shortcut.keys);
    let stacked = inner_w - cluster_w < MIN_INLINE_ACTION_WIDTH + CLUSTER_GAP;
    let action_w = if stacked {
        inner_w
    } else {
        (inner_w - cluster_w - CLUSTER_GAP).max(40.0)
    };
    let action_galley = ui.painter().layout(
        shortcut.what.to_owned(),
        FontId::proportional(ACTION_FONT_SIZE),
        Color32::PLACEHOLDER,
        action_w,
    );
    let cluster_h = KEY_HEIGHT + KEY_LIP;
    let row_h = if stacked {
        ROW_PAD_Y * 2.0 + action_galley.size().y + 4.0 + cluster_h
    } else {
        ROW_PAD_Y * 2.0 + action_galley.size().y.max(cluster_h)
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::hover());
    let hot = response.hovered();
    let painter = ui.painter();
    if hot {
        let hover_fill = rgb(mix_rgb(
            mix_rgb(colors.card, colors.chrome, 0.18),
            colors.accent,
            if palette.dark { 0.11 } else { 0.075 },
        ));
        painter.rect_filled(rect, CornerRadius::same(7), hover_fill);
    }
    let ink = palette.text;
    if stacked {
        painter.galley(
            Pos2::new(rect.left() + ROW_PAD_X, rect.top() + ROW_PAD_Y),
            action_galley.clone(),
            ink,
        );
        let cluster_center_y =
            rect.top() + ROW_PAD_Y + action_galley.size().y + 4.0 + cluster_h * 0.5;
        let right = rect.right() - ROW_PAD_X.max(STACK_CLUSTER_INSET);
        paint_chips(
            painter,
            right,
            cluster_center_y,
            shortcut.keys,
            colors,
            palette,
            hot,
        );
    } else {
        let center_y = rect.center().y;
        let text_pos = Pos2::new(
            rect.left() + ROW_PAD_X,
            center_y - action_galley.size().y * 0.5,
        );
        painter.galley(text_pos, action_galley, ink);
        paint_chips(
            painter,
            rect.right() - ROW_PAD_X,
            center_y,
            shortcut.keys,
            colors,
            palette,
            hot,
        );
    }
}

// ---------------------------------------------------------------------------
// Chips
// ---------------------------------------------------------------------------

fn key_font() -> FontId {
    FontId::proportional(KEY_FONT_SIZE)
}

fn chip_font() -> FontId {
    FontId::proportional(KEY_FONT_SIZE)
}

fn is_modifier(label: &str) -> bool {
    matches!(label, "Ctrl" | "Shift" | "Alt" | "Space")
}

fn chip_width(painter: &Painter, chip: Chip) -> f32 {
    match chip {
        Chip::Key(label) => {
            let text_w = painter
                .layout_no_wrap(label.to_owned(), key_font(), Color32::PLACEHOLDER)
                .size()
                .x;
            (text_w + 2.0 * KEY_PAD_X).max(KEY_MIN_WIDTH).ceil()
        }
        Chip::Mouse(_, label) => {
            let text_w = painter
                .layout_no_wrap(label.to_owned(), chip_font(), Color32::PLACEHOLDER)
                .size()
                .x;
            (6.0 + MOUSE_GLYPH_W + 3.0 + text_w + 7.0).ceil()
        }
        Chip::Button(_, label) => {
            let text_w = painter
                .layout_no_wrap(label.to_owned(), chip_font(), Color32::PLACEHOLDER)
                .size()
                .x;
            (6.0 + BUTTON_GLYPH_SIZE + 4.0 + text_w + 8.0).ceil()
        }
        Chip::Plus => painter
            .layout_no_wrap(
                "+".to_owned(),
                FontId::proportional(KEY_FONT_SIZE),
                Color32::PLACEHOLDER,
            )
            .size()
            .x
            .ceil()
            .max(6.0),
        Chip::Slash => painter
            .layout_no_wrap(
                "/".to_owned(),
                FontId::proportional(KEY_FONT_SIZE),
                Color32::PLACEHOLDER,
            )
            .size()
            .x
            .ceil()
            .max(5.0),
    }
}

const MOUSE_GLYPH_W: f32 = 11.0;
const MOUSE_GLYPH_H: f32 = 13.0;
const BUTTON_GLYPH_SIZE: f32 = 12.0;
const CHIP_HEIGHT: f32 = 21.0;

/// Total width of a shortcut cluster. All chips and connectors are laid out on
/// one line; if a caller passes a cluster wider than the card, the row stacks
/// the cluster below the action and right-aligns it inside the card inset.
fn measure_chips(painter: &Painter, chips: &[Chip]) -> (f32, f32) {
    let mut width = 0.0;
    for (index, &chip) in chips.iter().enumerate() {
        if index > 0 {
            width += CHIP_GAP;
        }
        width += chip_width(painter, chip);
    }
    (width, KEY_HEIGHT + KEY_LIP)
}

/// Paints a cluster so that its right edge lands on `right` and its keycaps are
/// vertically centred on `center_y`.
fn paint_chips(
    painter: &Painter,
    right: f32,
    center_y: f32,
    chips: &[Chip],
    colors: &ThemeColors,
    palette: &Palette,
    hot: bool,
) {
    let (total, _) = measure_chips(painter, chips);
    // Never let an unexpectedly wide cluster start outside the card: if it is
    // wider than the half card it was aligned from, start from the left inset
    // instead and clip is impossible because widths are measured with the same
    // fonts. `right` already includes ROW_PAD_X; a stacked row passes a safe
    // right edge. This guard only matters for absurdly narrow widths.
    let mut x = right - total;
    let mut first = true;
    for &chip in chips {
        if !first {
            x += CHIP_GAP;
        }
        first = false;
        let w = chip_width(painter, chip);
        match chip {
            Chip::Key(label) => {
                let rect = Rect::from_min_size(
                    Pos2::new(x, center_y - (KEY_HEIGHT + KEY_LIP) * 0.5),
                    Vec2::new(w, KEY_HEIGHT),
                );
                paint_keycap(
                    painter,
                    rect,
                    label,
                    colors,
                    palette,
                    is_modifier(label),
                    hot,
                );
            }
            Chip::Mouse(glyph, label) => {
                let rect = Rect::from_min_size(
                    Pos2::new(x, center_y - CHIP_HEIGHT * 0.5),
                    Vec2::new(w, CHIP_HEIGHT),
                );
                paint_mouse_chip(painter, rect, glyph, label, colors, palette, hot);
            }
            Chip::Button(icon, label) => {
                let rect = Rect::from_min_size(
                    Pos2::new(x, center_y - CHIP_HEIGHT * 0.5),
                    Vec2::new(w, CHIP_HEIGHT),
                );
                paint_button_chip(painter, rect, icon, label, colors, palette, hot);
            }
            Chip::Plus | Chip::Slash => {
                let symbol = if matches!(chip, Chip::Plus) { "+" } else { "/" };
                let galley = painter.layout_no_wrap(
                    symbol.to_owned(),
                    FontId::proportional(KEY_FONT_SIZE),
                    Color32::PLACEHOLDER,
                );
                let ink = if matches!(chip, Chip::Plus) {
                    rgb(mix_rgb(colors.text, colors.muted, 0.25))
                } else {
                    rgb(mix_rgb(colors.muted, colors.text, 0.15))
                };
                let pos = Pos2::new(
                    x + (w - galley.size().x) * 0.5,
                    center_y - galley.size().y * 0.5,
                );
                painter.galley(pos, galley, ink);
            }
        }
        x += w;
    }
}

fn paint_keycap(
    painter: &Painter,
    rect: Rect,
    label: &str,
    colors: &ThemeColors,
    palette: &Palette,
    modifier: bool,
    hot: bool,
) {
    let base = if modifier {
        mix_rgb(
            colors.card,
            colors.accent,
            if palette.dark { 0.24 } else { 0.14 },
        )
    } else {
        mix_rgb(
            colors.card,
            colors.text,
            if palette.dark { 0.12 } else { 0.075 },
        )
    };
    let base = if hot {
        mix_rgb(base, colors.accent, if palette.dark { 0.16 } else { 0.10 })
    } else {
        base
    };
    let lip = mix_rgb(base, colors.app_bg, if palette.dark { 0.46 } else { 0.30 });
    let radius = CornerRadius::same(KEY_RADIUS);
    painter.rect_filled(rect.translate(Vec2::new(0.0, KEY_LIP)), radius, rgb(lip));
    painter.rect_filled(rect, radius, rgb(base));
    let border = if modifier {
        ThemeColors::with_alpha(colors.accent, if hot { 160 } else { 96 })
    } else {
        ThemeColors::with_alpha(colors.muted, if hot { 130 } else { 78 })
    };
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    let galley = painter.layout_no_wrap(label.to_owned(), key_font(), Color32::PLACEHOLDER);
    let ink = if modifier {
        rgb(mix_rgb(
            colors.text,
            colors.accent,
            if palette.dark { 0.10 } else { 0.16 },
        ))
    } else {
        palette.text
    };
    let pos = Pos2::new(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5 - 0.25,
    );
    painter.galley(pos, galley, ink);
}

fn paint_mouse_chip(
    painter: &Painter,
    rect: Rect,
    glyph: MouseGlyph,
    label: &str,
    colors: &ThemeColors,
    palette: &Palette,
    hot: bool,
) {
    let fill = mix_rgb(
        colors.card,
        colors.accent,
        if hot {
            0.22
        } else {
            if palette.dark {
                0.18
            } else {
                0.12
            }
        },
    );
    let radius = CornerRadius::same(7);
    painter.rect_filled(rect, radius, rgb(fill));
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(
            1.0_f32,
            ThemeColors::with_alpha(colors.accent, if hot { 150 } else { 78 }),
        ),
        StrokeKind::Inside,
    );
    let glyph_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 6.0, rect.center().y - MOUSE_GLYPH_H * 0.5),
        Vec2::new(MOUSE_GLYPH_W, MOUSE_GLYPH_H),
    );
    paint_mouse(painter, glyph_rect, glyph, colors, palette);
    let galley = painter.layout_no_wrap(label.to_owned(), chip_font(), Color32::PLACEHOLDER);
    let pos = Pos2::new(
        rect.left() + 6.0 + MOUSE_GLYPH_W + 3.0,
        rect.center().y - galley.size().y * 0.5 - 0.25,
    );
    painter.galley(pos, galley, palette.text);
}

fn paint_button_chip(
    painter: &Painter,
    rect: Rect,
    icon: Icon,
    label: &str,
    colors: &ThemeColors,
    palette: &Palette,
    hot: bool,
) {
    let fill = if hot {
        mix_rgb(
            colors.card,
            colors.accent,
            if palette.dark { 0.18 } else { 0.11 },
        )
    } else {
        mix_rgb(colors.card, colors.chrome, 0.40)
    };
    let radius = CornerRadius::same(7);
    painter.rect_filled(rect, radius, rgb(fill));
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(
            1.0_f32,
            ThemeColors::with_alpha(colors.muted, if hot { 130 } else { 78 }),
        ),
        StrokeKind::Inside,
    );
    let icon_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 6.0, rect.center().y - BUTTON_GLYPH_SIZE * 0.5),
        Vec2::splat(BUTTON_GLYPH_SIZE),
    );
    ui_kit::paint_icon(painter, icon_rect, icon, palette.accent, 1.5);
    let galley = painter.layout_no_wrap(label.to_owned(), chip_font(), Color32::PLACEHOLDER);
    let pos = Pos2::new(
        rect.left() + 6.0 + BUTTON_GLYPH_SIZE + 4.0,
        rect.center().y - galley.size().y * 0.5 - 0.25,
    );
    painter.galley(pos, galley, palette.text);
}

// ---------------------------------------------------------------------------
// Hand-drawn mouse and section glyphs (16-grid consistent with ui_kit)
// ---------------------------------------------------------------------------

fn paint_mouse(
    painter: &Painter,
    rect: Rect,
    glyph: MouseGlyph,
    colors: &ThemeColors,
    palette: &Palette,
) {
    let w = rect.width();
    let h = rect.height();
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let at = |x: f32, y: f32| Pos2::new(rect.left() + x * w, rect.top() + y * h);
    let body = Rect::from_min_max(at(0.16, 0.04), at(0.84, 0.96));
    let radius = (0.30 * w).round().clamp(1.0, 255.0) as u8;
    let body_radius = CornerRadius {
        nw: radius,
        ne: radius,
        sw: radius,
        se: radius,
    };
    let outline = Stroke::new(1.25_f32, rgb(mix_rgb(colors.muted, colors.text, 0.55)));
    let accent = palette.accent;
    let button = |x0: f32, y0: f32, x1: f32, y1: f32, radius: u8, fill: Color32| {
        let rect = Rect::from_min_max(at(x0, y0), at(x1, y1));
        painter.rect_filled(rect, CornerRadius::same(radius), fill);
    };
    match glyph {
        MouseGlyph::Wheel => {
            button(0.415, 0.15, 0.585, 0.43, 2, accent);
            painter.rect_stroke(body, body_radius, outline, StrokeKind::Middle);
        }
        MouseGlyph::LeftDrag | MouseGlyph::DoubleClick | MouseGlyph::RightClick => {
            // Highlight the pressed button, then redraw the body outline on top
            // so the silhouette stays crisp.
            let left_pressed = !matches!(glyph, MouseGlyph::RightClick);
            let (r, corner) = if left_pressed {
                (
                    Rect::from_min_max(at(0.17, 0.05), at(0.49, 0.47)),
                    CornerRadius {
                        nw: radius,
                        ne: 2,
                        sw: 2,
                        se: 4,
                    },
                )
            } else {
                (
                    Rect::from_min_max(at(0.51, 0.05), at(0.83, 0.47)),
                    CornerRadius {
                        nw: 2,
                        ne: radius,
                        sw: 4,
                        se: 2,
                    },
                )
            };
            painter.rect_filled(r, corner, accent);
            painter.rect_stroke(body, body_radius, outline, StrokeKind::Middle);
            // Divider between left and right buttons and beneath the wheel.
            let divider = Stroke::new(1.0_f32, rgb(mix_rgb(colors.muted, colors.text, 0.35)));
            painter.line_segment([at(0.50, 0.05), at(0.50, 0.47)], divider);
            painter.line_segment([at(0.17, 0.47), at(0.83, 0.47)], divider);
            button(
                0.415,
                0.16,
                0.585,
                0.40,
                2,
                rgb(mix_rgb(colors.muted, colors.card, 0.35)),
            );
            if matches!(glyph, MouseGlyph::DoubleClick) {
                // A second click mark beside the mouse.
                button(0.90, 0.14, 1.06, 0.30, 2, accent);
                button(0.90, 0.38, 1.06, 0.54, 2, accent);
            }
        }
    }
}

fn paint_section_icon(painter: &Painter, rect: Rect, icon: SectionIcon, color: Color32) {
    match icon {
        SectionIcon::Builtin(icon) => ui_kit::paint_icon(painter, rect, icon, color, 1.55),
        SectionIcon::Zoom => {
            let g = GridPen::new(painter, rect, color, 1.5);
            g.ring(7.1, 7.1, 4.35);
            g.line(10.4, 10.4, 14.2, 14.2);
            g.line(7.1, 5.25, 7.1, 8.95);
            g.line(5.25, 7.1, 8.95, 7.1);
        }
        SectionIcon::Mouse => {
            let g = GridPen::new(painter, rect, color, 1.5);
            g.rrect(4.2, 1.7, 11.8, 14.3, 3.65);
            g.fill_rrect(7.15, 3.4, 8.85, 6.05, 0.85);
            g.line(8.0, 7.4, 8.0, 9.1);
        }
        SectionIcon::Select => {
            let g = GridPen::new(painter, rect, color, 1.5);
            g.rrect(5.3, 1.9, 13.9, 11.1, 1.8);
            g.rrect(2.1, 4.9, 10.7, 14.1, 1.8);
            g.line(4.5, 8.1, 8.3, 8.1);
            g.line(4.5, 10.5, 7.3, 10.5);
        }
    }
}

/// A tiny 16 x 16 grid pen mirroring `ui_kit`'s icon strokes for the few
/// help-specific glyphs that are not part of the toolbar icon set.
struct GridPen<'a> {
    painter: &'a Painter,
    origin: Pos2,
    scale: f32,
    stroke: Stroke,
}

impl<'a> GridPen<'a> {
    fn new(painter: &'a Painter, rect: Rect, color: Color32, stroke: f32) -> Self {
        let side = rect.width().min(rect.height()).max(0.0);
        let scale = side / 16.0;
        Self {
            painter,
            origin: rect.center() - Vec2::splat(side * 0.5),
            scale,
            stroke: Stroke::new(stroke * scale, color),
        }
    }
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.origin + Vec2::new(x * self.scale, y * self.scale)
    }
    fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32) {
        self.painter
            .line_segment([self.at(x0, y0), self.at(x1, y1)], self.stroke);
    }
    fn ring(&self, cx: f32, cy: f32, radius: f32) {
        self.painter
            .circle_stroke(self.at(cx, cy), radius * self.scale, self.stroke);
    }
    fn rrect(&self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        let rect = Rect::from_min_max(self.at(x0, y0), self.at(x1, y1));
        let radius = (radius * self.scale).round().clamp(0.0, 255.0) as u8;
        self.painter.rect_stroke(
            rect,
            CornerRadius::same(radius),
            self.stroke,
            StrokeKind::Middle,
        );
    }
    fn fill_rrect(&self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        let rect = Rect::from_min_max(self.at(x0, y0), self.at(x1, y1));
        let radius = (radius * self.scale).round().clamp(0.0, 255.0) as u8;
        self.painter
            .rect_filled(rect, CornerRadius::same(radius), self.stroke.color);
    }
}

// ---------------------------------------------------------------------------
// Footer
// ---------------------------------------------------------------------------

fn footer(ui: &mut Ui, colors: &ThemeColors, palette: &Palette, layout: HelpLayout) {
    let width = layout.inner_width;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, FOOTER_HEIGHT), Sense::hover());
    let painter = ui.painter();
    let top = rect.top() + 0.5;
    painter.hline(
        rect.x_range(),
        top,
        Stroke::new(1.0_f32, ThemeColors::with_alpha(colors.muted, 40)),
    );
    let text_y = top + 1.0 + (rect.bottom() - top - 1.0) * 0.5;
    let full = "Settings, library, notes and bookmarks stay on this computer.";
    let short = "Your settings, library and notes stay local.";
    let font = FontId::proportional(11.0);
    let esc_w = 32.0_f32;
    let close_word_w = painter
        .layout_no_wrap("Close".to_owned(), font.clone(), Color32::PLACEHOLDER)
        .size()
        .x;
    let right_group = esc_w + 6.0 + close_word_w;
    let dot_inset = 5.0;
    let text_x = rect.left() + dot_inset + 7.0;
    let full_w = painter
        .layout_no_wrap(full.to_owned(), font.clone(), Color32::PLACEHOLDER)
        .size()
        .x;
    let avail = rect.right() - text_x - right_group - 10.0;
    let sentence = if full_w <= avail {
        full
    } else {
        let short_w = painter
            .layout_no_wrap(short.to_owned(), font.clone(), Color32::PLACEHOLDER)
            .size()
            .x;
        if short_w <= avail {
            short
        } else {
            ""
        }
    };
    if !sentence.is_empty() {
        painter.circle_filled(
            Pos2::new(rect.left() + dot_inset, text_y),
            2.1,
            palette.accent,
        );
        let galley =
            painter.layout_no_wrap(sentence.to_owned(), font.clone(), Color32::PLACEHOLDER);
        painter.galley(
            Pos2::new(text_x, text_y - galley.size().y * 0.5),
            galley,
            palette.muted,
        );
    }
    // Right: [Esc] Close
    let esc_rect = Rect::from_min_size(
        Pos2::new(rect.right() - right_group, text_y - KEY_HEIGHT * 0.5 - 0.5),
        Vec2::new(esc_w, KEY_HEIGHT - 1.0),
    );
    paint_keycap(painter, esc_rect, "Esc", colors, palette, true, false);
    let close_galley = painter.layout_no_wrap("Close".to_owned(), font, Color32::PLACEHOLDER);
    painter.galley(
        Pos2::new(esc_rect.right() + 6.0, text_y - close_galley.size().y * 0.5),
        close_galley,
        palette.muted,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemePreset;
    use eframe::egui::{Context, Event, FullOutput, Modifiers, PointerButton, RawInput, Shape};

    struct Frame {
        output: FullOutput,
        report: Option<HelpFrameReport>,
    }

    /// Runs one headless egui frame showing the help card on `screen`.
    fn frame(
        ctx: &Context,
        colors: &ThemeColors,
        open: &mut bool,
        screen: Rect,
        events: Vec<Event>,
        time: f64,
    ) -> Frame {
        let raw = RawInput {
            screen_rect: Some(screen),
            time: Some(time),
            predicted_dt: 1.0 / 60.0,
            events,
            ..Default::default()
        };
        let mut report = None;
        let output = ctx.run(raw, |ctx| {
            report = show_impl(ctx, open, colors);
        });
        if report.as_ref().is_some_and(|r| r.close_clicked) {
            *open = false;
        }
        Frame { output, report }
    }

    fn screen(w: f32, h: f32) -> Rect {
        Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h))
    }

    fn primary(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::default(),
        }
    }

    /// Walks every shape and collects painted text together with its bounds.
    fn text_galleys(output: &FullOutput) -> Vec<(String, Rect)> {
        fn walk(shape: &Shape, out: &mut Vec<(String, Rect)>) {
            match shape {
                Shape::Text(text) => {
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    out.push((text.galley.text().to_owned(), rect));
                }
                Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &output.shapes {
            walk(&clipped.shape, &mut out);
        }
        out
    }

    fn painted_text(output: &FullOutput) -> String {
        text_galleys(output)
            .into_iter()
            .map(|(text, _)| text)
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn frame_text(output: &FullOutput) -> String {
        painted_text(output)
    }

    fn all_row_texts() -> Vec<&'static str> {
        SECTIONS
            .iter()
            .flat_map(|s| s.rows.iter().map(|r| r.what))
            .collect()
    }

    #[test]
    fn layout_is_two_columns_on_desktop_and_stacks_on_narrow_screens() {
        let normal = HelpLayout::for_screen(screen(1150.0, 880.0));
        assert_eq!(normal.columns, 2);
        assert_eq!(normal.outer_width, MAX_OUTER_WIDTH);
        assert!(normal.inner_width + 2.0 * normal.pad_x <= normal.outer_width + 0.01);
        let min = HelpLayout::for_screen(screen(560.0, 420.0));
        assert_eq!(min.columns, 1);
        assert!(
            min.outer_width <= 560.0,
            "card must fit the minimum window: {}",
            min.outer_width
        );
        assert!(
            min.body_max_height > 100.0,
            "scroll fallback keeps a usable body viewport: {}",
            min.body_max_height
        );
        let between = HelpLayout::for_screen(screen(760.0, 620.0));
        assert_eq!(between.columns, 1);
        assert!(between.outer_width <= 760.0);
        let wide = HelpLayout::for_screen(screen(1920.0, 1080.0));
        assert_eq!(wide.columns, 2);
        assert_eq!(
            wide.outer_width, MAX_OUTER_WIDTH,
            "the card never stretches across a 1080p desk"
        );
        // The left and right columns contain every section exactly once.
        let mut order: Vec<usize> = LEFT_COLUMN
            .iter()
            .chain(RIGHT_COLUMN.iter())
            .copied()
            .collect();
        order.sort_unstable();
        assert_eq!(
            order,
            (0..SECTIONS.len()).collect::<Vec<_>>(),
            "each section is placed once"
        );
    }

    #[test]
    fn every_preset_renders_and_fits_on_normal_and_tiny_windows() {
        for preset in ThemePreset::ALL {
            let colors = ThemeColors::preset(preset);
            for (tag, rect) in [
                ("desktop", screen(1280.0, 800.0)),
                ("minimum", screen(560.0, 420.0)),
            ] {
                let ctx = Context::default();
                ctx.set_pixels_per_point(1.0);
                let mut open = true;
                let mut last = None;
                for i in 0..4 {
                    last = Some(frame(
                        &ctx,
                        &colors,
                        &mut open,
                        rect,
                        vec![],
                        1.0 + i as f64 * 0.05,
                    ));
                }
                let last = last.expect("frames ran");
                let report = last.report.expect("help card laid out");
                assert!(
                    open,
                    "{} {tag}: stays open while just rendering",
                    preset.label()
                );
                assert!(
                    report.window_rect.left() >= rect.left() - 0.5,
                    "{} {tag}: {:?} escapes left",
                    preset.label(),
                    report.window_rect
                );
                assert!(
                    report.window_rect.right() <= rect.right() + 0.5,
                    "{} {tag}: {:?} escapes right",
                    preset.label(),
                    report.window_rect
                );
                assert!(
                    report.window_rect.top() >= rect.top() - 0.5,
                    "{} {tag}: {:?} escapes top",
                    preset.label(),
                    report.window_rect
                );
                assert!(
                    report.window_rect.bottom() <= rect.bottom() + 0.5,
                    "{} {tag}: {:?} escapes bottom",
                    preset.label(),
                    report.window_rect
                );
                assert!(
                    report.window_rect.width() <= rect.width() + 0.5,
                    "{} {tag}: window wider than screen",
                    preset.label()
                );
                assert!(
                    report.window_rect.height() <= rect.height() + 0.5,
                    "{} {tag}: window taller than screen",
                    preset.label()
                );
                assert!(
                    report.body_budget_height >= 80.0,
                    "{} {tag}: body budget {}",
                    preset.label(),
                    report.body_budget_height
                );
                let text = frame_text(&last.output);
                assert!(
                    text.contains("Shortcuts & Help"),
                    "{} {tag}: header painted",
                    preset.label()
                );
                assert!(
                    text.contains("Reading & pages") && text.contains("Zoom & fit"),
                    "{} {tag}: sections painted",
                    preset.label()
                );
                assert!(
                    text.contains("Files & window"),
                    "{} {tag}: all sections painted at {tag}",
                    preset.label()
                );
                if tag == "desktop" {
                    assert!(
                        !report.scrollable(),
                        "{} desktop: everything should fit without scrolling",
                        preset.label()
                    );
                } else {
                    assert!(
                        report.scrollable(),
                        "{} minimum: a 560x420 window needs the scroll fallback",
                        preset.label()
                    );
                }
                for (s, bounds) in text_galleys(&last.output) {
                    assert!(
                        bounds.left() >= report.window_rect.left() - 0.5,
                        "{} {tag}: '{s}' starts left of the card: {bounds:?}",
                        preset.label()
                    );
                    assert!(
                        bounds.right() <= report.window_rect.right() + 0.5,
                        "{} {tag}: '{s}' overflows right: {bounds:?}",
                        preset.label()
                    );
                }
            }
        }
    }

    #[test]
    fn normal_desktop_frames_need_no_scrolling_and_show_every_row() {
        for rect in [
            screen(1150.0, 880.0),
            screen(1280.0, 800.0),
            screen(1366.0, 768.0),
            screen(1440.0, 803.0),
            screen(1920.0, 1080.0),
        ] {
            let colors = ThemeColors::preset(ThemePreset::Night);
            let ctx = Context::default();
            ctx.set_pixels_per_point(1.0);
            let mut open = true;
            let mut last = None;
            for i in 0..4 {
                last = Some(frame(
                    &ctx,
                    &colors,
                    &mut open,
                    rect,
                    vec![],
                    1.0 + i as f64 * 0.05,
                ));
            }
            let last = last.expect("frames ran");
            let report = last.report.expect("help card laid out");
            assert!(
                !report.scrollable(),
                "help card should fit without scrolling on {rect:?}: content {} > budget {}",
                report.body_content_height,
                report.body_budget_height
            );
            assert!(
                report.window_rect.height() <= 760.0,
                "help card stays compact on {rect:?}: {} high",
                report.window_rect.height()
            );
            let text = frame_text(&last.output);
            for row in all_row_texts() {
                assert!(text.contains(row), "row '{row}' missing on {rect:?}");
            }
            // All painted text sits inside the window horizontally.
            for (s, bounds) in text_galleys(&last.output) {
                assert!(
                    bounds.left() >= report.window_rect.left()
                        && bounds.right() <= report.window_rect.right() + 0.5,
                    "'{s}' escapes the window {report:?}: {bounds:?}"
                );
            }
        }
    }

    #[test]
    fn tiny_window_is_scrollable_and_can_reach_the_last_section() {
        let colors = ThemeColors::preset(ThemePreset::LightSepia);
        let ctx = Context::default();
        ctx.set_pixels_per_point(1.0);
        let rect = screen(560.0, 420.0);
        let mut open = true;
        let mut last = None;
        for i in 0..4 {
            last = Some(frame(
                &ctx,
                &colors,
                &mut open,
                rect,
                vec![],
                1.0 + i as f64 * 0.05,
            ));
        }
        let first = last.expect("frames ran");
        let report = first.report.expect("help card laid out");
        assert!(report.scrollable());
        assert!(
            (report.body_scroll_offset).abs() < 0.01,
            "starts at the top"
        );
        // Wheel-scroll down over the body: the header stays put and the body offset grows.
        let body_center = Pos2::new(
            report.window_rect.center().x,
            report.window_rect.top() + 130.0,
        );
        let mut t = 1.30;
        let _ = frame(
            &ctx,
            &colors,
            &mut open,
            rect,
            vec![Event::PointerMoved(body_center)],
            t,
        );
        let mut offset = 0.0;
        for _ in 0..60 {
            t += 0.02;
            let wheel = Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, -80.0),
                modifiers: Modifiers::default(),
            };
            let f = frame(&ctx, &colors, &mut open, rect, vec![wheel], t);
            if let Some(r) = f.report {
                offset = r.body_scroll_offset;
                assert!(
                    r.window_rect.top() >= -0.5 && r.window_rect.bottom() <= rect.bottom() + 0.5,
                    "scrolling never pushes the card outside the window: {:?}",
                    r.window_rect
                );
                // Header and footer remain painted at their pinned positions.
                let text = frame_text(&f.output);
                assert!(
                    text.contains("Shortcuts & Help") && text.contains("Close"),
                    "header/footer stay painted while scrolling"
                );
            }
        }
        assert!(
            offset > 40.0,
            "wheel over the body scrolls the cards: offset {offset}"
        );
        // Let smooth scrolling settle at the bottom. The last tip in the card
        // must end up inside the visible body viewport, above the pinned footer.
        let mut tail = None;
        for _ in 0..40 {
            t += 0.03;
            tail = Some(frame(&ctx, &colors, &mut open, rect, vec![], t));
        }
        let tail = tail.expect("settle frames ran");
        let report = tail.report.expect("help card still laid out");
        let max_offset = (report.body_content_height - report.body_budget_height).max(0.0);
        assert!(
            report.body_scroll_offset >= max_offset - 1.0,
            "scrolling reaches the end of the card: offset {} max {max_offset}",
            report.body_scroll_offset
        );
        let last_tip = "Drop a book or image anywhere on the window to open it.";
        let (_, tip_bounds) = text_galleys(&tail.output)
            .into_iter()
            .find(|(s, _)| s == last_tip)
            .expect("last tip is painted");
        assert!(
            tip_bounds.top() >= report.window_rect.top() + 60.0
                && tip_bounds.bottom() <= report.window_rect.bottom() - 30.0,
            "the final section scrolls into view above the footer: tip {tip_bounds:?} window {:?}",
            report.window_rect
        );
    }

    #[test]
    fn reopening_on_a_larger_screen_starts_fresh_and_fits_without_scrolling() {
        let colors = ThemeColors::preset(ThemePreset::Day);
        let ctx = Context::default();
        ctx.set_pixels_per_point(1.0);
        let small = screen(560.0, 420.0);
        let large = screen(1280.0, 800.0);
        let mut open = true;
        let mut t = 1.0;
        for _ in 0..4 {
            let _ = frame(&ctx, &colors, &mut open, small, vec![], t);
            t += 0.05;
        }
        // Scroll the small card away from the top, then close it.
        let _ = frame(
            &ctx,
            &colors,
            &mut open,
            small,
            vec![Event::PointerMoved(Pos2::new(280.0, 160.0))],
            t,
        );
        t += 0.02;
        for _ in 0..10 {
            let wheel = Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, -80.0),
                modifiers: Modifiers::default(),
            };
            let _ = frame(&ctx, &colors, &mut open, small, vec![wheel], t);
            t += 0.02;
        }
        open = false;
        let _ = frame(&ctx, &colors, &mut open, small, vec![], t);
        t += 0.05;
        // Reopen after the app window has grown: the card must fit, unscrolled.
        open = true;
        let mut last = None;
        for _ in 0..4 {
            last = Some(frame(&ctx, &colors, &mut open, large, vec![], t));
            t += 0.05;
        }
        let report = last
            .expect("frames ran")
            .report
            .expect("help card laid out after reopening");
        assert!(
            !report.scrollable(),
            "large window after reopening should fit without scrolling: content {} budget {}",
            report.body_content_height,
            report.body_budget_height
        );
        assert!(
            report.body_scroll_offset.abs() < 0.01,
            "reopened card starts at the top, got offset {}",
            report.body_scroll_offset
        );
        assert!(
            report.window_rect.left() >= large.left() - 0.5
                && report.window_rect.right() <= large.right() + 0.5
        );
        assert!(
            report.window_rect.top() >= large.top() - 0.5
                && report.window_rect.bottom() <= large.bottom() + 0.5
        );
    }

    #[test]
    fn short_desktop_windows_scroll_instead_of_overflowing() {
        for rect in [
            screen(1280.0, 720.0),
            screen(1024.0, 600.0),
            screen(800.0, 600.0),
        ] {
            let colors = ThemeColors::preset(ThemePreset::Day);
            let ctx = Context::default();
            ctx.set_pixels_per_point(1.0);
            let mut open = true;
            let mut last = None;
            for i in 0..4 {
                last = Some(frame(
                    &ctx,
                    &colors,
                    &mut open,
                    rect,
                    vec![],
                    1.0 + i as f64 * 0.05,
                ));
            }
            let last = last.expect("frames ran");
            let report = last.report.expect("help card laid out");
            assert!(
                report.window_rect.left() >= rect.left() - 0.5
                    && report.window_rect.right() <= rect.right() + 0.5,
                "card stays on screen horizontally at {rect:?}: {:?}",
                report.window_rect
            );
            assert!(
                report.window_rect.top() >= rect.top() - 0.5
                    && report.window_rect.bottom() <= rect.bottom() + 0.5,
                "card stays on screen vertically at {rect:?}: {:?}",
                report.window_rect
            );
            assert!(
                report.scrollable(),
                "short window {rect:?} uses the scroll fallback (content {} budget {})",
                report.body_content_height,
                report.body_budget_height
            );
            assert!(
                report.body_budget_height >= 150.0,
                "short window {rect:?} keeps a useful body viewport: {}",
                report.body_budget_height
            );
            let text = frame_text(&last.output);
            assert!(
                text.contains("Shortcuts & Help") && text.contains("Close"),
                "header and footer are present at {rect:?}"
            );
        }
    }

    #[test]
    fn close_button_is_clickable_and_sets_open_false() {
        for (w, h) in [(900.0, 650.0), (560.0, 420.0)] {
            let colors = ThemeColors::preset(ThemePreset::Day);
            let ctx = Context::default();
            ctx.set_pixels_per_point(1.0);
            let rect = screen(w, h);
            let mut open = true;
            let mut last = None;
            for i in 0..4 {
                last = Some(frame(
                    &ctx,
                    &colors,
                    &mut open,
                    rect,
                    vec![],
                    1.0 + i as f64 * 0.05,
                ));
            }
            let last = last.expect("frames ran");
            let report = last.report.expect("laid out");
            // The header hints `Esc` just left of the right-most close button.
            let (_, esc_bounds) = text_galleys(&last.output)
                .into_iter()
                .filter(|(s, _)| s == "Esc")
                .min_by(|a, b| a.1.top().total_cmp(&b.1.top()))
                .expect("header shows the Esc hint");
            let target = Pos2::new(
                esc_bounds.center().x + 17.0 + 7.0 + 15.0,
                esc_bounds.center().y,
            );
            let _ = frame(
                &ctx,
                &colors,
                &mut open,
                rect,
                vec![Event::PointerMoved(target)],
                1.3,
            );
            let _ = frame(
                &ctx,
                &colors,
                &mut open,
                rect,
                vec![primary(target, true)],
                1.35,
            );
            let _ = frame(
                &ctx,
                &colors,
                &mut open,
                rect,
                vec![primary(target, false)],
                1.4,
            );
            assert!(!open, "{w}x{h}: clicking the painted close button closes the card (target {target:?}, window {:?})", report.window_rect);
            // Once closed, nothing is drawn and no report is produced.
            let closed = frame(&ctx, &colors, &mut open, rect, vec![], 1.45);
            assert!(closed.report.is_none());
            assert!(!painted_text(&closed.output).contains("Shortcuts & Help"));
        }
    }

    #[test]
    fn shortcut_content_covers_core_actions_and_modes() {
        let mut text = String::new();
        for section in &SECTIONS {
            text.push_str(section.title);
            text.push(' ');
            if let Some(tip) = section.tip {
                text.push_str(tip);
                text.push(' ');
            }
            for row in section.rows {
                text.push_str(row.what);
                text.push(' ');
                for chip in row.keys {
                    match chip {
                        Chip::Key(k) => {
                            text.push_str(k);
                            text.push(' ');
                        }
                        Chip::Mouse(_, l) | Chip::Button(_, l) => {
                            text.push_str(l);
                            text.push(' ');
                        }
                        Chip::Plus => text.push_str("+ "),
                        Chip::Slash => text.push_str("/ "),
                    }
                }
            }
        }
        for needle in [
            "Reading & pages",
            "Zoom & fit",
            "Mouse & gestures",
            "Select, copy & highlight",
            "Find & panels",
            "Files & window",
            "Previous / next page",
            "First / last page",
            "Toggle Single page / Scroll",
            "Reset zoom to fit",
            "Zoom to 100%",
            "Fit page / fit width",
            "Zoom in Single & Multi; scroll in Scroll & Flow",
            "Zoom in Scroll & Flow without losing your place",
            "Reset zoom on the reading surface; in Scroll your place stays put",
            "Select text; drag moves image-only pages",
            "Pan temporarily while in Select mode",
            "Toggle Pan mode (like the toolbar's Pan button)",
            "Copy the selected text",
            "Toggle the toolbar's Highlighter palette",
            "Copy or Highlight; on a highlight: recolour or remove",
            "Clear the selection (when no dialog is open)",
            "Pick a preset swatch, or mix a custom shade and click Highlight.",
            "Find in the document",
            "Next match",
            "Previous match",
            "Open the sidebar tabs",
            "Toggle the scrubber; drag its thumb to jump",
            "Open a book",
            "Open Settings",
            "Toggle fullscreen",
            "Close dialogs & search; leave fullscreen",
            "Hide the toolbar; Esc or the floating button restores it",
            "Open your local library",
        ] {
            assert!(
                text.contains(needle),
                "shortcut reference must mention '{needle}'"
            );
        }
        // The old plain paragraph format and unverified claims must stay gone.
        assert!(
            !text.contains("Ctrl+0"),
            "Ctrl+0 is not bound; reset is plain 0 or R"
        );
        assert!(
            !text.contains("Space+drag"),
            "Space+drag is not implemented"
        );
        assert!(
            is_modifier("Ctrl")
                && is_modifier("Shift")
                && is_modifier("Alt")
                && is_modifier("Space")
        );
        assert!(!is_modifier("F") && !is_modifier("Enter") && !is_modifier("Esc"));
    }

    #[test]
    fn every_row_stays_inside_the_card_at_every_supported_width() {
        for width in [
            560.0_f32, 600.0, 720.0, 760.0, 800.0, 824.0, 900.0, 1024.0, 1280.0, 1920.0,
        ] {
            let colors = ThemeColors::preset(ThemePreset::LightSepia);
            let ctx = Context::default();
            ctx.set_pixels_per_point(1.0);
            let rect = screen(width, if width < 700.0 { 420.0 } else { 880.0 });
            let mut open = true;
            let mut last = None;
            for i in 0..4 {
                last = Some(frame(
                    &ctx,
                    &colors,
                    &mut open,
                    rect,
                    vec![],
                    1.0 + i as f64 * 0.05,
                ));
            }
            let last = last.expect("frames ran");
            let report = last.report.expect("laid out");
            let win = report.window_rect;
            assert!(
                win.width() <= rect.width() + 0.5,
                "width {width}: window {} wider than screen",
                win.width()
            );
            assert!(
                win.left() >= rect.left() - 0.5 && win.right() <= rect.right() + 0.5,
                "width {width}: window {win:?} leaves screen"
            );
            assert!(
                report.body_budget_height >= 80.0,
                "width {width}: body budget {}",
                report.body_budget_height
            );
            let text = frame_text(&last.output);
            for row in all_row_texts() {
                assert!(text.contains(row), "width {width}: row '{row}' missing");
            }
            for (s, bounds) in text_galleys(&last.output) {
                assert!(
                    bounds.left() >= win.left() - 0.5 && bounds.right() <= win.right() + 0.5,
                    "width {width}: '{s}' escapes horizontally: {bounds:?} vs {win:?}"
                );
            }
        }
    }
}
