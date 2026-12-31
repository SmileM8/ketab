//! Custom client-side title bar and window resize grips.
//!
//! The native window decorations are disabled in `main.rs`, so this module
//! paints the top bar (brand mark, wordmark, optional document title and the
//! three window buttons) from the active [`ThemeColors`]. Everything is
//! vector drawn and recoloured on every call, so switching between Day, Night,
//! both sepia presets and a custom palette is immediate.
//!
//! Call [`show`] once per frame, before the application's own top panels.
//! It returns a small [`TitleBarResponse`] describing which controls were
//! activated this frame; the viewport commands are sent internally.
//!
//! Note: winit 0.30 draws undecorated Windows windows without native resize
//! borders, so [`show`] also installs thin, invisible drag handles on the
//! window edges and corners. They use `ViewportCommand::BeginResize` and are
//! removed while the window is maximized or fullscreen.

use crate::logo;
use crate::theme::{luma, mix_rgb, ThemeColors};
use eframe::egui::{
    self, pos2, Color32, CornerRadius, CursorIcon, FontId, Id, Order, Painter, PointerButton, Pos2,
    Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, ViewportCommand, WidgetInfo,
    WidgetType,
};

/// Height of the custom title bar, in logical points.
pub const TITLE_BAR_HEIGHT: f32 = 36.0;

/// `TopBottomPanel` id. Deliberately distinct from the application's panels
/// (`ketab-top`, `ketab-search`, `ketab-status`).
const PANEL_ID: &str = "ketab-titlebar";
const RESIZE_AREA_ID: &str = "ketab-titlebar-resize-grips";

const LEFT_PADDING: f32 = 12.0;
const RIGHT_PADDING: f32 = 8.0;
const MARK_SIZE: f32 = 20.0;
const MARK_GAP: f32 = 8.0;
const WORDMARK_SIZE: f32 = 14.0;
const SUBTITLE_SIZE: f32 = 12.5;
/// Distance from the wordmark to the accent dot, and from the dot to the title.
const DOT_GAP_LEFT: f32 = 10.0;
const DOT_RADIUS: f32 = 2.0;
const DOT_GAP_RIGHT: f32 = 8.0;
/// Breathing room between the end of the title text and the first caption button.
const TEXT_BUTTON_GAP: f32 = 10.0;
/// Smallest available title width worth drawing; below this the title is dropped.
const MIN_SUBTITLE_WIDTH: f32 = 24.0;

const BUTTON_SIZE: Vec2 = Vec2::new(40.0, 26.0);
const BUTTON_GAP: f32 = 4.0;
const BUTTON_RADIUS: u8 = 8;
const HOVER_TIME: f32 = 0.12;
const ICON_STROKE: f32 = 1.35;

/// Thickness of the invisible resize border along the top, left, right and
/// bottom edges. Kept small so content and scrollbars near the edge stay usable.
const RESIZE_EDGE: f32 = 4.0;
/// Width/height of the corner resize targets (top corners are only
/// `RESIZE_EDGE` tall so they never cover the caption buttons).
const CORNER_GRIP: f32 = 10.0;

/// What happened in the title bar during this frame.
///
/// The window commands are sent by [`show`] itself; the flags are handy for
/// tests and for callers that want to react to a window-button press.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TitleBarResponse {
    /// `false` only when the bar was skipped because the window is fullscreen.
    pub shown: bool,
    /// The minimize button was clicked this frame.
    pub minimized: bool,
    /// Maximize or restore was requested (button click or double-click).
    pub maximize_toggled: bool,
    /// With `maximize_toggled`, `true` means the window was restored rather
    /// than maximized.
    pub restored: bool,
    /// The close button was clicked this frame.
    pub close_requested: bool,
}

/// Paint the custom title bar and, unless the window is maximized or
/// fullscreen, its invisible edge/corner resize grips.
///
/// Call this once per frame before any other top-level panel. `colors` is read
/// fresh every call so live theme edits apply on the very next frame. `title`
/// is the current document/library title; a trailing `" - Ketab"` suffix (as
/// sent to the OS title) is removed for display, and `"Ketab"`/empty titles
/// simply show the brand. Long titles are elided with `…` and reveal the full
/// text in a tooltip.
///
/// In fullscreen the function is a no-op returning `TitleBarResponse::default()`,
/// so callers do not need to branch on the fullscreen state themselves.
pub fn show(ctx: &egui::Context, colors: &ThemeColors, title: &str) -> TitleBarResponse {
    let mut result = TitleBarResponse::default();

    let (fullscreen, maximized, focused) = ctx.input(|i| {
        let viewport = i.viewport();
        (
            viewport.fullscreen.unwrap_or(false),
            viewport.maximized.unwrap_or(false),
            i.focused,
        )
    });
    if fullscreen {
        return result;
    }

    let palette = Palette::new(colors, focused);
    let context = title_context(title);

    egui::TopBottomPanel::top(PANEL_ID)
        .exact_height(TITLE_BAR_HEIGHT)
        .resizable(false)
        // egui's panels paint a separator line by default, even with a custom
        // frame. That hairline survived beneath the title bar and made it look
        // detached from the toolbar; this chrome is one uninterrupted surface.
        .show_separator_line(false)
        .frame(egui::Frame::NONE.fill(palette.bar_bottom))
        .show(ctx, |ui| {
            result.shown = true;
            title_bar_ui(ui, &palette, context.as_deref(), maximized, &mut result);
        });

    show_resize_grips(ctx, maximized);
    result
}

// ---------------------------------------------------------------------------
// Geometry (pure, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Layout {
    /// Everything left of the caption buttons: brand, title, and empty space.
    drag: Rect,
    minimize: Rect,
    maximize: Rect,
    close: Rect,
}

impl Layout {
    fn new(bar: Rect) -> Self {
        let button_top = bar.center().y - BUTTON_SIZE.y * 0.5;
        let close = Rect::from_min_size(
            Pos2::new(bar.right() - RIGHT_PADDING - BUTTON_SIZE.x, button_top),
            BUTTON_SIZE,
        );
        let maximize = Rect::from_min_size(
            Pos2::new(close.left() - BUTTON_GAP - BUTTON_SIZE.x, button_top),
            BUTTON_SIZE,
        );
        let minimize = Rect::from_min_size(
            Pos2::new(maximize.left() - BUTTON_GAP - BUTTON_SIZE.x, button_top),
            BUTTON_SIZE,
        );
        let drag = Rect::from_min_max(bar.min, Pos2::new(minimize.left(), bar.bottom()));
        Self {
            drag,
            minimize,
            maximize,
            close,
        }
    }

    /// Right edge of the area available to the title text.
    fn text_right(&self) -> f32 {
        self.minimize.left() - TEXT_BUTTON_GAP
    }
}

#[derive(Clone, Copy, Debug)]
struct ResizeZone {
    rect: Rect,
    direction: egui::ResizeDirection,
    cursor: CursorIcon,
}

/// Invisible resize targets around the window edges and corners.
///
/// Zones never overlap each other. The top-left and top-right corners are only
/// `RESIZE_EDGE` tall so the top strip stops above the caption buttons; the
/// bottom corners are square `CORNER_GRIP` targets.
fn resize_zones(screen: Rect) -> Vec<ResizeZone> {
    let (l, t, r, b) = (screen.left(), screen.top(), screen.right(), screen.bottom());
    let e = RESIZE_EDGE;
    let cw = CORNER_GRIP.min(screen.width() * 0.2);
    let ch = CORNER_GRIP.min(screen.height() * 0.2);
    if !screen.is_finite() || screen.width() < 8.0 * e || screen.height() < 8.0 * e {
        return Vec::new();
    }
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
        Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1))
    };
    vec![
        ResizeZone {
            rect: rect(l, t, l + cw, t + e),
            direction: egui::ResizeDirection::NorthWest,
            cursor: CursorIcon::ResizeNwSe,
        },
        ResizeZone {
            rect: rect(r - cw, t, r, t + e),
            direction: egui::ResizeDirection::NorthEast,
            cursor: CursorIcon::ResizeNeSw,
        },
        ResizeZone {
            rect: rect(l + cw, t, r - cw, t + e),
            direction: egui::ResizeDirection::North,
            cursor: CursorIcon::ResizeVertical,
        },
        ResizeZone {
            rect: rect(l, t + e, l + e, b - ch),
            direction: egui::ResizeDirection::West,
            cursor: CursorIcon::ResizeHorizontal,
        },
        ResizeZone {
            rect: rect(r - e, t + e, r, b - ch),
            direction: egui::ResizeDirection::East,
            cursor: CursorIcon::ResizeHorizontal,
        },
        ResizeZone {
            rect: rect(l + cw, b - e, r - cw, b),
            direction: egui::ResizeDirection::South,
            cursor: CursorIcon::ResizeVertical,
        },
        ResizeZone {
            rect: rect(l, b - ch, l + cw, b),
            direction: egui::ResizeDirection::SouthWest,
            cursor: CursorIcon::ResizeNeSw,
        },
        ResizeZone {
            rect: rect(r - cw, b - ch, r, b),
            direction: egui::ResizeDirection::SouthEast,
            cursor: CursorIcon::ResizeNwSe,
        },
    ]
}

/// Turn the OS-style title into the optional secondary text after the wordmark.
fn title_context(title: &str) -> Option<String> {
    let first_line = title.lines().next().unwrap_or("");
    let cleaned: String = first_line
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = cleaned.trim();
    let mut text = trimmed;
    if let Some(before) = trimmed.strip_suffix("Ketab") {
        let before = before.trim_end();
        if let Some(before_dash) = before.strip_suffix('-') {
            // Only a spaced " - Ketab" suffix is the OS title decorator; a
            // filename such as "My-Ketab" is left untouched.
            if before_dash.chars().last().is_some_and(char::is_whitespace) {
                text = before_dash.trim();
            }
        }
    }
    if text.is_empty() || text.eq_ignore_ascii_case("ketab") {
        None
    } else {
        Some(text.to_owned())
    }
}

// ---------------------------------------------------------------------------
// Palette
// ---------------------------------------------------------------------------

struct Palette {
    bar_top: Color32,
    bar_bottom: Color32,
    wordmark: Color32,
    subtitle: Color32,
    separator: Color32,
    icon_idle: [u8; 3],
    icon_hover: [u8; 3],
    hover_fill: [u8; 3],
    pressed_fill: [u8; 3],
    close_hover: [u8; 3],
    close_pressed: [u8; 3],
    close_ink: [u8; 3],
}

#[inline]
fn rgb(rgb: [u8; 3]) -> Color32 {
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

fn srgb_luminance(rgb: [u8; 3]) -> f32 {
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
fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f32 {
    let (la, lb) = (srgb_luminance(a), srgb_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Black or white, whichever reads better on `background`.
fn contrast_ink(background: [u8; 3]) -> [u8; 3] {
    if contrast_ratio(background, [255, 255, 255]) >= contrast_ratio(background, [0, 0, 0]) {
        [255, 255, 255]
    } else {
        [0, 0, 0]
    }
}

/// A saturated, clearly red accent can double as the close-button danger fill.
/// Rust, amber and orange accents (Night, both sepia presets) stay distinct
/// from the destructive red so Close never looks like a primary action.
fn is_red_accent(accent: [u8; 3]) -> bool {
    accent[0] >= 140
        && accent[1] <= 70
        && accent[2] <= 80
        && u16::from(accent[0]) >= 2 * u16::from(accent[1])
}

/// Hover / pressed fills and icon ink for the Close button.
fn danger_palette(colors: &ThemeColors, dark: bool) -> ([u8; 3], [u8; 3], [u8; 3]) {
    let accent = colors.accent;
    if is_red_accent(accent) {
        let ink = contrast_ink(accent);
        let pressed = mix_rgb(accent, [0, 0, 0], if ink[0] > 127 { 0.16 } else { 0.08 });
        return (accent, pressed, ink);
    }
    // A dedicated warm red, lightly tinted toward the accent (and lifted a
    // little on dark surfaces) so it belongs to the palette while remaining
    // unmistakably destructive.
    let base = if dark { [198, 56, 48] } else { [196, 43, 28] };
    let mut hover = mix_rgb(base, accent, if dark { 0.08 } else { 0.06 });
    if contrast_ratio(hover, [255, 255, 255]) < 4.5 {
        hover = mix_rgb(hover, [0, 0, 0], 0.12);
    }
    let pressed = mix_rgb(hover, [0, 0, 0], 0.20);
    (hover, pressed, [255, 255, 255])
}

impl Palette {
    fn new(colors: &ThemeColors, focused: bool) -> Self {
        let dark = luma(colors.chrome) < 0.45;
        let top = mix_rgb(colors.chrome, colors.card, if dark { 0.34 } else { 0.42 });
        // End on exactly the toolbar's surface colour. The title bar and the
        // toolbar below it then read as one continuous surface; there is no
        // divider, tint step or seam between the window chrome and the app.
        let bottom = colors.chrome;

        let wordmark = mix_rgb(colors.text, colors.chrome, if focused { 0.0 } else { 0.45 });
        let subtitle = mix_rgb(
            colors.muted,
            colors.chrome,
            if focused { 0.0 } else { 0.28 },
        );
        let icon_idle = mix_rgb(colors.text, colors.chrome, if focused { 0.0 } else { 0.40 });
        let icon_hover = mix_rgb(colors.text, colors.chrome, if focused { 0.0 } else { 0.10 });
        let hover_fill = mix_rgb(colors.card, colors.text, 0.07);
        let pressed_fill = mix_rgb(colors.card, colors.text, 0.16);
        let (close_hover, close_pressed, close_ink) = danger_palette(colors, dark);

        Self {
            bar_top: rgb(top),
            bar_bottom: rgb(bottom),
            wordmark: rgb(wordmark),
            subtitle: rgb(subtitle),
            separator: ThemeColors::with_alpha(colors.accent, if focused { 235 } else { 110 }),
            icon_idle,
            icon_hover,
            hover_fill,
            pressed_fill,
            close_hover,
            close_pressed,
            close_ink,
        }
    }
}

// ---------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------

fn title_bar_ui(
    ui: &mut Ui,
    palette: &Palette,
    context: Option<&str>,
    maximized: bool,
    result: &mut TitleBarResponse,
) {
    let width = ui.available_width();
    let (bar, _) = ui.allocate_exact_size(Vec2::new(width, TITLE_BAR_HEIGHT), Sense::hover());
    let layout = Layout::new(bar);
    let painter = ui.painter().clone();
    paint_background(&painter, bar, palette);

    let cy = bar.center().y;
    let accent = |x: f32, y: f32| pos2(x, y);
    let text_left = bar.left() + LEFT_PADDING;

    // Brand mark.
    let mark = Rect::from_center_size(
        accent(text_left + MARK_SIZE * 0.5, cy),
        Vec2::splat(MARK_SIZE),
    );
    logo::paint(&painter, mark);

    // Wordmark.
    let word_galley = painter.layout_no_wrap(
        "Ketab".to_owned(),
        FontId::proportional(WORDMARK_SIZE),
        palette.wordmark,
    );
    let word_pos = accent(mark.right() + MARK_GAP, cy - word_galley.size().y * 0.5);
    let word_right = word_pos.x + word_galley.size().x;
    painter.galley(word_pos, word_galley, palette.wordmark);

    // Optional current-document context, elided to the space before the buttons.
    let mut tooltip: Option<&str> = None;
    if let Some(context) = context {
        let dot_x = word_right + DOT_GAP_LEFT + DOT_RADIUS;
        let title_x = dot_x + DOT_RADIUS + DOT_GAP_RIGHT;
        let available = layout.text_right() - title_x;
        if available >= MIN_SUBTITLE_WIDTH {
            painter.circle_filled(accent(dot_x, cy), DOT_RADIUS, palette.separator);
            let mut job = egui::text::LayoutJob::simple_singleline(
                context.to_owned(),
                FontId::proportional(SUBTITLE_SIZE),
                palette.subtitle,
            );
            job.wrap.max_width = available;
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            job.wrap.overflow_character = Some('…');
            let galley = painter.layout_job(job);
            if galley.elided {
                tooltip = Some(context);
            }
            let title_pos = accent(title_x, cy - galley.size().y * 0.5);
            painter.galley(title_pos, galley, palette.subtitle);
        }
    }

    // Drag surface: everything to the left of the caption buttons. The top
    // `RESIZE_EDGE` strip is covered by the foreground resize grip.
    let drag_id = ui.id().with("drag");
    let drag_response = ui.interact(layout.drag, drag_id, Sense::click_and_drag());
    let drag_response = if let Some(full_title) = tooltip {
        drag_response.on_hover_text(full_title)
    } else {
        drag_response
    };
    let accessible_title = context.unwrap_or("Ketab");
    drag_response.widget_info(|| {
        WidgetInfo::labeled(
            WidgetType::Other,
            true,
            format!("Window title bar: {accessible_title}. Drag to move, double-click to maximize or restore."),
        )
    });
    if drag_response.double_clicked() {
        request_toggle_maximize(ui.ctx(), maximized, result);
    } else if drag_response.drag_started_by(PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }

    // Caption buttons, pinned to the top-right.
    let minimize = caption_button(
        ui,
        layout.minimize,
        ui.id().with("minimize"),
        CaptionIcon::Minimize,
        palette,
        false,
        "Minimize window",
    );
    if minimize.clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
        result.minimized = true;
    }

    let (maximize_icon, maximize_tip) = if maximized {
        (CaptionIcon::Restore, "Restore window")
    } else {
        (CaptionIcon::Maximize, "Maximize window")
    };
    let maximize = caption_button(
        ui,
        layout.maximize,
        ui.id().with("maximize"),
        maximize_icon,
        palette,
        false,
        maximize_tip,
    );
    if maximize.clicked() {
        request_toggle_maximize(ui.ctx(), maximized, result);
    }

    let close = caption_button(
        ui,
        layout.close,
        ui.id().with("close"),
        CaptionIcon::Close,
        palette,
        true,
        "Close window",
    );
    if close.clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        result.close_requested = true;
    }
}

fn request_toggle_maximize(ctx: &egui::Context, maximized: bool, result: &mut TitleBarResponse) {
    ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    result.maximize_toggled = true;
    result.restored = maximized;
}

fn paint_background(painter: &Painter, bar: Rect, palette: &Palette) {
    // One quiet vertical gradient that melts into the toolbar colour at the
    // bottom. No rule, hairline or border is painted here: separators made the
    // custom title bar look like a detached strip above the app.
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(bar.left_top(), palette.bar_top);
    mesh.colored_vertex(bar.right_top(), palette.bar_top);
    mesh.colored_vertex(bar.right_bottom(), palette.bar_bottom);
    mesh.colored_vertex(bar.left_bottom(), palette.bar_bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(mesh));
}

#[allow(clippy::too_many_arguments)]
fn caption_button(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    icon: CaptionIcon,
    palette: &Palette,
    danger: bool,
    tooltip: &str,
) -> Response {
    let response = ui.interact(rect, id, Sense::click());
    let hover = ui
        .ctx()
        .animate_bool_with_time(id.with("hover"), response.hovered(), HOVER_TIME);
    let pressed = response.is_pointer_button_down_on();
    let emphasis = if pressed { 1.0 } else { hover };

    let fill = if pressed {
        rgb(if danger {
            palette.close_pressed
        } else {
            palette.pressed_fill
        })
    } else if hover > 0.0 {
        ThemeColors::with_alpha(
            if danger {
                palette.close_hover
            } else {
                palette.hover_fill
            },
            (hover * 255.0).round().clamp(0.0, 255.0) as u8,
        )
    } else {
        Color32::TRANSPARENT
    };
    let ink = if danger {
        rgb(mix_rgb(palette.icon_idle, palette.close_ink, emphasis))
    } else {
        rgb(mix_rgb(palette.icon_idle, palette.icon_hover, emphasis))
    };

    let painter = ui.painter();
    if fill.a() > 0 {
        painter.rect_filled(rect, CornerRadius::same(BUTTON_RADIUS), fill);
    }
    paint_caption_icon(painter, rect, icon, ink);

    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, tooltip));
    response.on_hover_text(tooltip)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptionIcon {
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn arc_points(center: Pos2, radius: f32, start_deg: f32, end_deg: f32, steps: usize) -> Vec<Pos2> {
    (0..=steps)
        .map(|i| {
            let angle = (start_deg + (end_deg - start_deg) * i as f32 / steps as f32).to_radians();
            Pos2::new(
                center.x + radius * angle.cos(),
                center.y + radius * angle.sin(),
            )
        })
        .collect()
}

/// Crisp vector caption glyphs, centred in `rect`.
fn paint_caption_icon(painter: &Painter, rect: Rect, icon: CaptionIcon, ink: Color32) {
    let c = rect.center();
    let stroke = Stroke::new(ICON_STROKE, ink);
    match icon {
        CaptionIcon::Minimize => {
            let bar = Rect::from_center_size(c, Vec2::new(10.0, 1.4));
            painter.rect_filled(bar, CornerRadius::same(1), ink);
        }
        CaptionIcon::Maximize => {
            let square = Rect::from_center_size(c, Vec2::splat(10.0));
            painter.rect_stroke(square, CornerRadius::same(2), stroke, StrokeKind::Inside);
        }
        CaptionIcon::Restore => {
            // Two overlapping rounded windows: a full front square and the
            // visible top/right bracket (with a short bottom stub) behind it.
            let side = 8.4;
            let d = 2.1;
            let front =
                Rect::from_center_size(Pos2::new(c.x - d * 0.5, c.y + d * 0.5), Vec2::splat(side));
            let back =
                Rect::from_center_size(Pos2::new(c.x + d * 0.5, c.y - d * 0.5), Vec2::splat(side));
            let r = 1.3;

            let mut pts = vec![
                pos2(front.right() + 0.5, back.bottom()),
                pos2(back.right() - r, back.bottom()),
            ];
            pts.extend(
                arc_points(pos2(back.right() - r, back.bottom() - r), r, 90.0, 0.0, 4)
                    .into_iter()
                    .skip(1),
            );
            pts.push(pos2(back.right(), back.top() + r));
            pts.extend(
                arc_points(pos2(back.right() - r, back.top() + r), r, 0.0, -90.0, 4)
                    .into_iter()
                    .skip(1),
            );
            pts.extend(arc_points(
                pos2(back.left() + r, back.top() + r),
                r,
                -90.0,
                -180.0,
                4,
            ));
            pts.push(pos2(back.left(), front.top() - 0.45));
            painter.line(pts, stroke);

            painter.rect_stroke(front, CornerRadius::same(2), stroke, StrokeKind::Inside);
        }
        CaptionIcon::Close => {
            let half = 4.3;
            painter.line_segment(
                [pos2(c.x - half, c.y - half), pos2(c.x + half, c.y + half)],
                stroke,
            );
            painter.line_segment(
                [pos2(c.x - half, c.y + half), pos2(c.x + half, c.y - half)],
                stroke,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Invisible resize grips
// ---------------------------------------------------------------------------

fn show_resize_grips(ctx: &egui::Context, maximized: bool) {
    if maximized {
        return;
    }
    let screen = ctx.screen_rect();
    let zones = resize_zones(screen);
    if zones.is_empty() {
        return;
    }
    // One tiny foreground Area per grip, sized exactly to its strip. A single
    // full-screen Area would register a hover widget covering the whole
    // viewport on the top layer, which would hide every widget underneath it
    // from egui's hit testing. With small Areas, only the grip strips sit above
    // the application and ordinary clicks elsewhere pass straight through.
    for (index, zone) in zones.into_iter().enumerate() {
        let size = zone.rect.size();
        egui::Area::new(Id::new((RESIZE_AREA_ID, index)))
            .order(Order::Foreground)
            .fixed_pos(zone.rect.min)
            .movable(false)
            .constrain(false)
            .sense(Sense::hover())
            .show(ctx, |ui| {
                ui.set_min_size(size);
                let (rect, response) = ui.allocate_exact_size(size, Sense::drag());
                debug_assert_eq!(rect, zone.rect);
                if response.hovered() || response.dragged() {
                    ui.ctx().set_cursor_icon(zone.cursor);
                }
                if response.drag_started_by(PointerButton::Primary) {
                    ui.ctx()
                        .send_viewport_cmd(ViewportCommand::BeginResize(zone.direction));
                }
                response
                    .widget_info(|| WidgetInfo::labeled(WidgetType::Other, true, "Resize window"));
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zones_overlap(a: Rect, b: Rect) -> bool {
        let overlap = a.intersect(b);
        overlap.width() > 0.0 && overlap.height() > 0.0
    }

    fn bar() -> Rect {
        Rect::from_min_size(Pos2::ZERO, Vec2::new(1150.0, TITLE_BAR_HEIGHT))
    }

    fn commands(output: &egui::FullOutput) -> Vec<ViewportCommand> {
        output
            .viewport_output
            .values()
            .flat_map(|v| v.commands.clone())
            .collect()
    }

    fn run_frame(
        ctx: &egui::Context,
        colors: &ThemeColors,
        title: &str,
        events: Vec<egui::Event>,
        time: f64,
        fullscreen: bool,
        maximized: bool,
        focused: bool,
    ) -> (TitleBarResponse, egui::FullOutput, f32) {
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1150.0, 880.0))),
            time: Some(time),
            events,
            focused,
            ..Default::default()
        };
        let info = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        info.fullscreen = Some(fullscreen);
        info.maximized = Some(maximized);
        info.focused = Some(focused);
        let mut response = TitleBarResponse::default();
        let mut available_top = 0.0;
        let output = ctx.run(raw, |ctx| {
            response = show(ctx, colors, title);
            available_top = ctx.available_rect().top();
        });
        (response, output, available_top)
    }

    fn pointer(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        }
    }

    #[test]
    fn title_bar_is_slim() {
        assert!((34.0..=38.0).contains(&TITLE_BAR_HEIGHT));
    }

    #[test]
    fn layout_pins_buttons_to_the_top_right() {
        let bar = bar();
        let layout = Layout::new(bar);
        for button in [layout.minimize, layout.maximize, layout.close] {
            assert_eq!(button.size(), BUTTON_SIZE);
            assert!(
                bar.contains_rect(button),
                "{button:?} must sit inside the bar"
            );
        }
        // Close is right-most and inset by RIGHT_PADDING; buttons share one row
        // with equal gaps, ordered Minimize, Maximize/Restore, Close.
        assert_eq!(layout.close.right(), bar.right() - RIGHT_PADDING);
        assert_eq!(layout.close.left() - layout.maximize.right(), BUTTON_GAP);
        assert_eq!(layout.maximize.left() - layout.minimize.right(), BUTTON_GAP);
        assert_eq!(layout.minimize.top(), layout.close.top());
        assert_eq!(layout.minimize.center().y, bar.center().y);
        // Baseline check against the actual rendered numbers for a 1150 pt window.
        assert_eq!(
            layout.close,
            Rect::from_min_size(Pos2::new(1102.0, 5.0), BUTTON_SIZE)
        );
        assert_eq!(layout.maximize.min.x, 1058.0);
        assert_eq!(layout.minimize.min.x, 1014.0);
        // The top resize strip ends where the buttons begin, so it can never
        // swallow a caption-button click.
        let top_strip_bottom = bar.top() + RESIZE_EDGE;
        assert!(
            top_strip_bottom <= layout.minimize.top(),
            "top grip {top_strip_bottom} vs buttons {}",
            layout.minimize.top()
        );
        // Right-hand resize strip starts to the right of the button cluster.
        assert_eq!(bar.right() - RESIZE_EDGE, 1146.0);
        assert_eq!(layout.close.right(), 1142.0);
        assert!(bar.right() - RESIZE_EDGE > layout.close.right());
    }

    #[test]
    fn drag_area_covers_title_and_never_overlaps_buttons() {
        let bar = bar();
        let layout = Layout::new(bar);
        assert_eq!(layout.drag.min, bar.min);
        assert_eq!(layout.drag.right(), layout.minimize.left());
        assert_eq!(layout.drag.bottom(), bar.bottom());
        for button in [layout.minimize, layout.maximize, layout.close] {
            assert!(!zones_overlap(layout.drag, button));
        }
        // All the brand and title live comfortably inside the drag area.
        assert!(layout.text_right() < layout.drag.right());
        assert!(layout.text_right() - (bar.left() + LEFT_PADDING + MARK_SIZE + MARK_GAP) > 150.0);
        // Tiny windows still produce a sane, non-overlapping layout.
        let small = Layout::new(Rect::from_min_size(
            Pos2::ZERO,
            Vec2::new(300.0, TITLE_BAR_HEIGHT),
        ));
        assert!(small.minimize.left() > 0.0);
        assert!(small.drag.width() > 0.0);
        assert!(!zones_overlap(small.drag, small.minimize));
    }

    #[test]
    fn resize_zones_cover_all_edges_and_corners_without_overlap() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1150.0, 880.0));
        let zones = resize_zones(screen);
        assert_eq!(zones.len(), 8);
        for zone in &zones {
            assert!(zone.rect.width() > 0.0 && zone.rect.height() > 0.0);
            assert!(
                screen.contains_rect(zone.rect),
                "{zone:?} escapes the window"
            );
            for other in &zones {
                if !std::ptr::eq(zone, other) {
                    assert!(
                        !zones_overlap(zone.rect, other.rect),
                        "{zone:?} overlaps {other:?}"
                    );
                }
            }
        }
        let contains = |x: f32, y: f32| {
            zones
                .iter()
                .find(|z| z.rect.contains(pos2(x, y)))
                .map(|z| (z.direction, z.cursor))
        };
        assert_eq!(
            contains(1.0, 1.0),
            Some((egui::ResizeDirection::NorthWest, CursorIcon::ResizeNwSe))
        );
        assert_eq!(
            contains(1149.0, 1.0),
            Some((egui::ResizeDirection::NorthEast, CursorIcon::ResizeNeSw))
        );
        assert_eq!(
            contains(575.0, 1.5),
            Some((egui::ResizeDirection::North, CursorIcon::ResizeVertical))
        );
        assert_eq!(
            contains(1.5, 440.0),
            Some((egui::ResizeDirection::West, CursorIcon::ResizeHorizontal))
        );
        assert_eq!(
            contains(1148.5, 440.0),
            Some((egui::ResizeDirection::East, CursorIcon::ResizeHorizontal))
        );
        assert_eq!(
            contains(575.0, 878.5),
            Some((egui::ResizeDirection::South, CursorIcon::ResizeVertical))
        );
        assert_eq!(
            contains(1.0, 879.0),
            Some((egui::ResizeDirection::SouthWest, CursorIcon::ResizeNeSw))
        );
        assert_eq!(
            contains(1149.0, 879.0),
            Some((egui::ResizeDirection::SouthEast, CursorIcon::ResizeNwSe))
        );
        assert_eq!(contains(575.0, 440.0), None);
        // Degenerate windows do not get any grips.
        assert!(resize_zones(Rect::from_min_size(Pos2::ZERO, Vec2::new(16.0, 16.0))).is_empty());
    }

    #[test]
    fn resize_zones_never_cover_caption_buttons() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1150.0, 880.0));
        let zones = resize_zones(screen);
        let layout = Layout::new(Rect::from_min_size(
            Pos2::ZERO,
            Vec2::new(1150.0, TITLE_BAR_HEIGHT),
        ));
        for button in [layout.minimize, layout.maximize, layout.close] {
            for zone in &zones {
                assert!(
                    !zones_overlap(button, zone.rect),
                    "button {button:?} covered by {zone:?}"
                );
            }
        }
        // The drag surface inside the outer resize strips is free too.
        let drag_inside = Rect::from_min_max(pos2(RESIZE_EDGE, RESIZE_EDGE), layout.drag.max);
        for zone in &zones {
            assert!(
                !zones_overlap(drag_inside, zone.rect),
                "drag area covered by {zone:?}"
            );
        }
    }

    #[test]
    fn title_context_cleans_os_title() {
        assert_eq!(title_context(""), None);
        assert_eq!(title_context("   "), None);
        assert_eq!(title_context("Ketab"), None);
        assert_eq!(title_context("ketab"), None);
        assert_eq!(title_context("Library - Ketab"), Some("Library".into()));
        assert_eq!(title_context("Dune.epub - Ketab"), Some("Dune.epub".into()));
        assert_eq!(title_context("Dune.epub"), Some("Dune.epub".into()));
        assert_eq!(
            title_context("  Library  -  Ketab "),
            Some("Library".into())
        );
        assert_eq!(
            title_context("My - Ketab.pdf"),
            Some("My - Ketab.pdf".into())
        );
        assert_eq!(
            title_context("First line\nSecond line"),
            Some("First line".into())
        );
        assert_eq!(title_context("Tab\there"), Some("Tab here".into()));
    }

    #[test]
    fn every_preset_keeps_close_readable() {
        for preset in crate::theme::ThemePreset::ALL {
            let colors = ThemeColors::preset(preset);
            let dark = luma(colors.chrome) < 0.45;
            let (hover, pressed, ink) = danger_palette(&colors, dark);
            assert!(
                contrast_ratio(hover, ink) >= 4.5,
                "{preset:?} close hover contrast {} (hover {hover:?}, ink {ink:?})",
                contrast_ratio(hover, ink)
            );
            assert!(
                contrast_ratio(pressed, ink) >= 4.5,
                "{preset:?} close pressed contrast"
            );
            // The neutral hover stays quiet; danger is visibly redder.
            let neutral = mix_rgb(colors.card, colors.text, 0.07);
            assert_ne!(hover, neutral);
            assert!(
                hover[0] > hover[1] + 70 && hover[0] > hover[2] + 70,
                "{preset:?} danger fill should be red: {hover:?}"
            );
            assert!(
                dark == colors.is_dark() || matches!(preset, crate::theme::ThemePreset::Day),
                "sanity for {preset:?}"
            );
        }
    }

    #[test]
    fn red_custom_accent_is_used_for_close_and_contrast_holds() {
        let mut colors = ThemeColors::preset(crate::theme::ThemePreset::Night);
        colors.accent = [220, 38, 38];
        let (hover, pressed, ink) = danger_palette(&colors, true);
        assert_eq!(hover, [220, 38, 38]);
        assert_eq!(ink, [255, 255, 255]);
        assert!(contrast_ratio(pressed, ink) >= 4.5);

        colors.accent = [255, 70, 70];
        let (hover, pressed, ink) = danger_palette(&colors, true);
        assert_eq!(hover, [255, 70, 70]);
        assert_eq!(ink, [0, 0, 0]);
        assert!(contrast_ratio(pressed, ink) >= 4.5);

        // Very light / odd custom accents cannot make white-on-red unreadable.
        for accent in [
            [255, 255, 255],
            [255, 200, 0],
            [0, 255, 180],
            [10, 10, 10],
            [155, 83, 39],
        ] {
            colors.accent = accent;
            let (hover, pressed, ink) = danger_palette(&colors, false);
            assert!(
                contrast_ratio(hover, ink) >= 4.5,
                "accent {accent:?} broke hover contrast"
            );
            assert!(
                contrast_ratio(pressed, ink) >= 4.5,
                "accent {accent:?} broke pressed contrast"
            );
        }
    }

    #[test]
    fn palette_tracks_active_theme_and_focus() {
        let day = ThemeColors::preset(crate::theme::ThemePreset::Day);
        let night = ThemeColors::preset(crate::theme::ThemePreset::Night);
        let light = Palette::new(&day, true);
        let dark = Palette::new(&night, true);
        assert_ne!(light.bar_top, dark.bar_top);
        assert!(
            srgb_luminance([light.bar_top.r(), light.bar_top.g(), light.bar_top.b()])
                > srgb_luminance([dark.bar_top.r(), dark.bar_top.g(), dark.bar_top.b()])
        );
        // Active wordmark is brighter/more contrasted than the inactive one.
        let inactive = Palette::new(&day, false);
        assert_ne!(light.wordmark, inactive.wordmark);
        assert_ne!(light.separator, inactive.separator);
        // Live theme edits are picked up on the next Palette::new call.
        let mut custom = day;
        custom.chrome = [30, 30, 60];
        custom.card = [40, 40, 80];
        custom.app_bg = [10, 10, 20];
        let custom_palette = Palette::new(&custom, true);
        assert_ne!(custom_palette.bar_top, light.bar_top);
    }

    #[test]
    fn titlebar_bottom_matches_toolbar_and_paints_no_separator_rule() {
        for preset in crate::theme::ThemePreset::ALL {
            let colors = ThemeColors::preset(preset);
            let palette = Palette::new(&colors, true);
            let bottom = [
                palette.bar_bottom.r(),
                palette.bar_bottom.g(),
                palette.bar_bottom.b(),
            ];
            assert_eq!(
                bottom, colors.chrome,
                "{preset:?}: title bar must end on the toolbar colour"
            );
        }

        // Render the background alone: the only primitive is the soft gradient
        // mesh. A hairline or border would appear as a separate line shape.
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(crate::theme::ThemePreset::Night);
        let palette = Palette::new(&colors, true);
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let (bar, _) =
                    ui.allocate_exact_size(Vec2::new(600.0, TITLE_BAR_HEIGHT), Sense::hover());
                paint_background(ui.painter(), bar, &palette);
            });
        });
        fn count_lines(shape: &egui::Shape) -> usize {
            match shape {
                egui::Shape::LineSegment { .. } => 1,
                egui::Shape::Vec(shapes) => shapes.iter().map(count_lines).sum(),
                _ => 0,
            }
        }
        assert_eq!(
            output
                .shapes
                .iter()
                .map(|s| count_lines(&s.shape))
                .sum::<usize>(),
            0,
            "title bar must not paint a horizontal rule"
        );
        assert!(
            output
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Mesh(mesh) if mesh.vertices.len() == 4)),
            "title bar should keep only its soft gradient surface"
        );
    }

    #[test]
    fn full_titlebar_panel_paints_no_egui_separator_under_the_controls() {
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(crate::theme::ThemePreset::Night);
        let _ = run_frame(
            &ctx,
            &colors,
            "Library - Ketab",
            vec![],
            0.0,
            false,
            false,
            true,
        );
        let (_, output, _) = run_frame(
            &ctx,
            &colors,
            "Library - Ketab",
            vec![],
            1.0 / 60.0,
            false,
            false,
            true,
        );
        fn wide_horizontal_rules(shape: &egui::Shape, out: &mut Vec<([Pos2; 2], Stroke)>) {
            match shape {
                egui::Shape::LineSegment { points, stroke } => {
                    let dx = (points[1].x - points[0].x).abs();
                    let dy = (points[1].y - points[0].y).abs();
                    if dx >= 900.0 && dy < 0.01 && stroke.width > 0.0 && stroke.color.a() > 0 {
                        out.push((*points, *stroke));
                    }
                }
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        wide_horizontal_rules(shape, out);
                    }
                }
                _ => {}
            }
        }
        let mut rules = Vec::new();
        for clipped in &output.shapes {
            wide_horizontal_rules(&clipped.shape, &mut rules);
        }
        assert!(rules.is_empty(), "title bar panel still draws a full-width separator under the caption controls: {rules:?}");
    }

    #[test]
    fn show_draws_a_36pt_panel_before_the_app_content() {
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(crate::theme::ThemePreset::Day);
        // First frame warms up fonts and widget geometry.
        let _ = run_frame(
            &ctx,
            &colors,
            "Library - Ketab",
            vec![],
            0.0,
            false,
            false,
            true,
        );
        let (response, output, available_top) = run_frame(
            &ctx,
            &colors,
            "Library - Ketab",
            vec![],
            1.0 / 60.0,
            false,
            false,
            true,
        );
        assert!(response.shown);
        assert_eq!(
            response,
            TitleBarResponse {
                shown: true,
                ..Default::default()
            }
        );
        assert_eq!(
            available_top, TITLE_BAR_HEIGHT,
            "the title bar must reserve exactly its height"
        );
        assert!(
            commands(&output).is_empty(),
            "idle title bar sends no viewport commands"
        );
    }

    #[test]
    fn fullscreen_skips_the_bar_and_its_grips() {
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(crate::theme::ThemePreset::Night);
        let _ = run_frame(
            &ctx,
            &colors,
            "Dune.epub - Ketab",
            vec![],
            0.0,
            true,
            false,
            true,
        );
        let (response, output, available_top) = run_frame(
            &ctx,
            &colors,
            "Dune.epub - Ketab",
            vec![],
            1.0 / 60.0,
            true,
            false,
            true,
        );
        assert!(!response.shown);
        assert_eq!(response, TitleBarResponse::default());
        assert_eq!(
            available_top, 0.0,
            "fullscreen leaves the whole viewport to the reader"
        );
        assert!(commands(&output).is_empty());
        // Leaving fullscreen brings the bar back.
        let (response, _, available_top) = run_frame(
            &ctx,
            &colors,
            "Dune.epub - Ketab",
            vec![],
            2.0 / 60.0,
            false,
            false,
            true,
        );
        assert!(response.shown);
        assert_eq!(available_top, TITLE_BAR_HEIGHT);
    }

    #[test]
    fn caption_buttons_send_viewport_commands() {
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(crate::theme::ThemePreset::Day);
        let layout = Layout::new(bar());

        // Warm up: the first frame registers widgets for next-frame hit testing.
        let _ = run_frame(&ctx, &colors, "Ketab", vec![], 0.0, false, false, true);

        // egui counts double/triple clicks by time alone (0.3 s / 0.6 s), so
        // leave a >0.6 s pause between these separate click scenarios.
        // Minimize.
        let pos = layout.minimize.center();
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![egui::Event::PointerMoved(pos)],
            1.02,
            false,
            false,
            true,
        );
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![pointer(pos, true)],
            1.04,
            false,
            false,
            true,
        );
        let (response, output, _) = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![pointer(pos, false)],
            1.06,
            false,
            false,
            true,
        );
        assert!(response.minimized, "minimize button should report a click");
        assert!(!response.maximize_toggled && !response.close_requested);
        assert!(
            commands(&output).contains(&ViewportCommand::Minimized(true)),
            "commands: {:?}",
            commands(&output)
        );

        // Maximize (window currently not maximized).
        let pos = layout.maximize.center();
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![egui::Event::PointerMoved(pos)],
            2.02,
            false,
            false,
            true,
        );
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![pointer(pos, true)],
            2.04,
            false,
            false,
            true,
        );
        let (response, output, _) = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![pointer(pos, false)],
            2.06,
            false,
            false,
            true,
        );
        assert!(response.maximize_toggled && !response.restored);
        assert!(
            commands(&output).contains(&ViewportCommand::Maximized(true)),
            "commands: {:?}",
            commands(&output)
        );

        // Restore (window reported as maximized).
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![egui::Event::PointerMoved(pos)],
            3.02,
            false,
            true,
            true,
        );
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![pointer(pos, true)],
            3.04,
            false,
            true,
            true,
        );
        let (response, output, _) = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![pointer(pos, false)],
            3.06,
            false,
            true,
            true,
        );
        assert!(response.maximize_toggled && response.restored);
        assert!(
            commands(&output).contains(&ViewportCommand::Maximized(false)),
            "commands: {:?}",
            commands(&output)
        );

        // The title double-click also toggles maximize, without starting a drag.
        let title_pos = pos2(300.0, TITLE_BAR_HEIGHT * 0.5);
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![egui::Event::PointerMoved(title_pos)],
            4.02,
            false,
            false,
            true,
        );
        for (i, pressed) in [true, false, true, false].into_iter().enumerate() {
            let time = 4.04 + i as f64 * 0.04;
            let (response, output, _) = run_frame(
                &ctx,
                &colors,
                "Ketab",
                vec![pointer(title_pos, pressed)],
                time,
                false,
                false,
                true,
            );
            if i == 3 {
                assert!(
                    response.maximize_toggled,
                    "second release should double-click"
                );
                assert!(
                    commands(&output).contains(&ViewportCommand::Maximized(true)),
                    "commands: {:?}",
                    commands(&output)
                );
                assert!(!commands(&output).contains(&ViewportCommand::StartDrag));
            }
        }

        // Close.
        let pos = layout.close.center();
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![egui::Event::PointerMoved(pos)],
            5.02,
            false,
            false,
            true,
        );
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![pointer(pos, true)],
            5.04,
            false,
            false,
            true,
        );
        let (response, output, _) = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![pointer(pos, false)],
            5.06,
            false,
            false,
            true,
        );
        assert!(response.close_requested);
        assert!(
            commands(&output).contains(&ViewportCommand::Close),
            "commands: {:?}",
            commands(&output)
        );
    }

    #[test]
    fn dragging_the_title_starts_a_window_drag() {
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(crate::theme::ThemePreset::Night);
        let _ = run_frame(
            &ctx,
            &colors,
            "Dune.epub - Ketab",
            vec![],
            0.0,
            false,
            false,
            true,
        );
        let start = pos2(300.0, TITLE_BAR_HEIGHT * 0.5);
        let _ = run_frame(
            &ctx,
            &colors,
            "Dune.epub - Ketab",
            vec![egui::Event::PointerMoved(start)],
            0.02,
            false,
            false,
            true,
        );
        let _ = run_frame(
            &ctx,
            &colors,
            "Dune.epub - Ketab",
            vec![pointer(start, true)],
            0.04,
            false,
            false,
            true,
        );
        // Move beyond egui's drag threshold before releasing.
        let mut dragging = false;
        for (i, x) in [306.0_f32, 314.0, 330.0, 360.0].into_iter().enumerate() {
            let time = 0.06 + i as f64 * 0.03;
            let (_, output, _) = run_frame(
                &ctx,
                &colors,
                "Dune.epub - Ketab",
                vec![egui::Event::PointerMoved(pos2(x, start.y + 2.0))],
                time,
                false,
                false,
                true,
            );
            if commands(&output).contains(&ViewportCommand::StartDrag) {
                dragging = true;
            }
        }
        assert!(
            dragging,
            "dragging the title area must request a native window drag"
        );
        let (response, _, _) = run_frame(
            &ctx,
            &colors,
            "Dune.epub - Ketab",
            vec![pointer(pos2(360.0, start.y + 2.0), false)],
            0.20,
            false,
            false,
            true,
        );
        assert!(!response.maximize_toggled, "a drag is not a double-click");
    }

    #[test]
    fn edge_drag_requests_a_native_resize() {
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(crate::theme::ThemePreset::Day);
        let _ = run_frame(&ctx, &colors, "Ketab", vec![], 0.0, false, false, true);
        let start = pos2(1149.0, 440.0);
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![egui::Event::PointerMoved(start)],
            0.02,
            false,
            false,
            true,
        );
        let mut resizing = false;
        // A pure drag-sense grip starts the native resize as soon as the
        // primary button goes down — no drag threshold to lose the first pixels.
        let (_, output, _) = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![pointer(start, true)],
            0.04,
            false,
            false,
            true,
        );
        resizing |=
            commands(&output).contains(&ViewportCommand::BeginResize(egui::ResizeDirection::East));
        for (i, x) in [1146.0_f32, 1140.0, 1130.0].into_iter().enumerate() {
            let time = 0.06 + i as f64 * 0.03;
            let (_, output, _) = run_frame(
                &ctx,
                &colors,
                "Ketab",
                vec![egui::Event::PointerMoved(pos2(x, 440.0))],
                time,
                false,
                false,
                true,
            );
            if commands(&output)
                .contains(&ViewportCommand::BeginResize(egui::ResizeDirection::East))
            {
                resizing = true;
            }
        }
        assert!(
            resizing,
            "dragging the right edge must request an East resize"
        );
    }

    #[test]
    fn every_edge_and_corner_starts_its_native_resize() {
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(crate::theme::ThemePreset::Night);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1150.0, 880.0));
        let zones = resize_zones(screen);
        let _ = run_frame(&ctx, &colors, "Ketab", vec![], 0.0, false, false, true);
        for (i, zone) in zones.iter().enumerate() {
            let pos = zone.rect.center();
            let base = 0.5 + i as f64 * 0.4;
            let _ = run_frame(
                &ctx,
                &colors,
                "Ketab",
                vec![egui::Event::PointerMoved(pos)],
                base,
                false,
                false,
                true,
            );
            let (_, output, _) = run_frame(
                &ctx,
                &colors,
                "Ketab",
                vec![pointer(pos, true)],
                base + 0.02,
                false,
                false,
                true,
            );
            let cmds = commands(&output);
            assert!(
                cmds.contains(&ViewportCommand::BeginResize(zone.direction)),
                "{:?} at {pos:?} should begin its resize, got {cmds:?}",
                zone.direction
            );
            assert!(
                !cmds.contains(&ViewportCommand::StartDrag),
                "a resize grip must never start a window drag"
            );
            let _ = run_frame(
                &ctx,
                &colors,
                "Ketab",
                vec![pointer(pos, false)],
                base + 0.04,
                false,
                false,
                true,
            );
        }
    }

    #[test]
    fn maximized_windows_have_no_resize_grips() {
        let ctx = egui::Context::default();
        let colors = ThemeColors::preset(crate::theme::ThemePreset::Day);
        let _ = run_frame(&ctx, &colors, "Ketab", vec![], 0.0, false, true, true);
        let start = pos2(1149.0, 440.0);
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![egui::Event::PointerMoved(start)],
            0.02,
            false,
            true,
            true,
        );
        let _ = run_frame(
            &ctx,
            &colors,
            "Ketab",
            vec![pointer(start, true)],
            0.04,
            false,
            true,
            true,
        );
        let mut resizing = false;
        for (i, x) in [1146.0_f32, 1140.0, 1130.0].into_iter().enumerate() {
            let time = 0.06 + i as f64 * 0.03;
            let (_, output, _) = run_frame(
                &ctx,
                &colors,
                "Ketab",
                vec![egui::Event::PointerMoved(pos2(x, 440.0))],
                time,
                false,
                true,
                true,
            );
            if commands(&output)
                .iter()
                .any(|c| matches!(c, ViewportCommand::BeginResize(_)))
            {
                resizing = true;
            }
        }
        assert!(
            !resizing,
            "a maximized window must not start a resize from its screen edge"
        );
    }
}
