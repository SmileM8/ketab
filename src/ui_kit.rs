//! Theme-aware toolbar controls and a compact, hand-drawn vector icon set.
//!
//! [`button`] and [`icon_button`] replace default egui buttons in the reading
//! chrome. Every colour is derived from [`ThemeColors`], so the same controls
//! work in Day, Night, both sepia palettes and arbitrary user palettes.

use crate::theme::{mix_rgb, ThemeColors};
use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontId, Painter, Pos2, Rect, Response, Sense, Shape,
    Stroke, StrokeKind, Ui, Vec2,
};

/// Height of every toolbar button, in points.
pub const BUTTON_HEIGHT: f32 = 30.0;
const BUTTON_RADIUS: u8 = 8;
const BUTTON_PAD_X: f32 = 11.0;
const BUTTON_FONT_SIZE: f32 = 13.0;
const ICON_SIZE: f32 = 16.0;
const ICON_GAP: f32 = 5.0;
const ICON_STROKE: f32 = 1.6;
const HOVER_TIME: f32 = 0.10;
#[allow(dead_code)]
const DIVIDER_SIZE: Vec2 = Vec2::new(8.0, 22.0);

/// A vector icon that can be painted by [`paint_icon`] or placed in a [`button`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Open,
    ChevronLeft,
    ChevronRight,
    Minus,
    Plus,
    Search,
    Scrubber,
    Fullscreen,
    ExitFullscreen,
    CollapseUp,
    CollapseDown,
    Library,
    Settings,
    TextSettings,
    Help,
    Close,
    Single,
    Scroll,
    Flow,
    FitWidth,
    FitPage,
    Reset,
    Contents,
    Notes,
    Bookmarks,
    Book,
    Folder,
    Check,
    Pan,
    Highlighter,
}

impl Icon {
    /// Every icon variant, in the order above (handy for previews and sweeps).
    #[allow(dead_code)]
    pub const ALL: [Icon; 30] = [
        Icon::Open,
        Icon::ChevronLeft,
        Icon::ChevronRight,
        Icon::Minus,
        Icon::Plus,
        Icon::Search,
        Icon::Scrubber,
        Icon::Fullscreen,
        Icon::ExitFullscreen,
        Icon::CollapseUp,
        Icon::CollapseDown,
        Icon::Library,
        Icon::Settings,
        Icon::TextSettings,
        Icon::Help,
        Icon::Close,
        Icon::Single,
        Icon::Scroll,
        Icon::Flow,
        Icon::FitWidth,
        Icon::FitPage,
        Icon::Reset,
        Icon::Contents,
        Icon::Notes,
        Icon::Bookmarks,
        Icon::Book,
        Icon::Folder,
        Icon::Check,
        Icon::Pan,
        Icon::Highlighter,
    ];

    /// Human-readable name, used as a fallback tooltip and accessibility label.
    pub const fn name(self) -> &'static str {
        match self {
            Icon::Open => "Open",
            Icon::ChevronLeft => "Previous",
            Icon::ChevronRight => "Next",
            Icon::Minus => "Zoom out",
            Icon::Plus => "Zoom in",
            Icon::Search => "Search",
            Icon::Scrubber => "Page scrubber",
            Icon::Fullscreen => "Fullscreen",
            Icon::ExitFullscreen => "Exit fullscreen",
            Icon::CollapseUp => "Collapse toolbar",
            Icon::CollapseDown => "Expand toolbar",
            Icon::Library => "Library",
            Icon::Settings => "Settings",
            Icon::TextSettings => "Text appearance",
            Icon::Help => "Help",
            Icon::Close => "Close",
            Icon::Single => "Single page",
            Icon::Scroll => "Continuous scroll",
            Icon::Flow => "Text columns",
            Icon::FitWidth => "Fit width",
            Icon::FitPage => "Fit page",
            Icon::Reset => "Reset",
            Icon::Contents => "Contents",
            Icon::Notes => "Notes",
            Icon::Bookmarks => "Bookmarks",
            Icon::Book => "Book",
            Icon::Folder => "Folder",
            Icon::Check => "Check",
            Icon::Pan => "Pan",
            Icon::Highlighter => "Highlighter",
        }
    }
}

#[inline]
fn rgb(rgb: [u8; 3]) -> Color32 {
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

/// WCAG relative luminance (sRGB-linearised) of an RGB8 colour.
fn luminance(rgb: [u8; 3]) -> f32 {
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

/// WCAG contrast ratio between two opaque colours (1.0 .. 21.0).
#[allow(dead_code)]
fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Ink for text/icons drawn on an accent fill. Picks black or white, whichever
/// contrasts more; for the built-in palettes this is dark on Night/Dark sepia
/// and white on Day/Light sepia. The worst-case contrast for any accent is 4.58:1.
fn accent_ink(accent: [u8; 3]) -> Color32 {
    let l = luminance(accent);
    if (l + 0.05) / 0.05 >= 1.05 / (l + 0.05) {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

/// Fill, outline and foreground for one button state.
fn button_palette(
    colors: &ThemeColors,
    active: bool,
    enabled: bool,
    hover: f32,
    pressed: bool,
) -> (Color32, Stroke, Color32) {
    let idle = mix_rgb(colors.card, colors.chrome, 0.25);
    if !enabled {
        let fill = mix_rgb(idle, colors.chrome, 0.55);
        return (
            rgb(fill),
            Stroke::new(1.0_f32, ThemeColors::with_alpha(colors.muted, 36)),
            rgb(colors.muted),
        );
    }
    if active || pressed {
        let rim = mix_rgb(colors.accent, [0, 0, 0], 0.16);
        return (
            rgb(colors.accent),
            Stroke::new(1.0_f32, rgb(rim)),
            accent_ink(colors.accent),
        );
    }
    let t = hover.clamp(0.0, 1.0);
    let hot = mix_rgb(idle, colors.accent, 0.20);
    let fill = mix_rgb(idle, hot, t);
    let rim_rgb = mix_rgb(colors.muted, colors.accent, t);
    let rim_alpha = (64.0 + (184.0 - 64.0) * t).round() as u8;
    (
        rgb(fill),
        Stroke::new(1.0_f32, ThemeColors::with_alpha(rim_rgb, rim_alpha)),
        rgb(colors.text),
    )
}

/// Custom pill button with an optional vector icon and optional text label.
///
/// Minimum height is 30 pt. The button is 30 pt square when `label` is empty,
/// otherwise its width is the laid-out label plus icon, gap and padding.
/// `active` paints an accent fill with automatically contrasting ink;
/// `enabled == false` dims the button, removes click sensing and leaves hover
/// sensing intact so `.on_hover_text(...)` still works.
pub fn button(
    ui: &mut Ui,
    label: &str,
    icon: Option<Icon>,
    active: bool,
    enabled: bool,
    colors: &ThemeColors,
) -> Response {
    let accessible = if label.is_empty() {
        icon.map_or("Button", Icon::name)
    } else {
        label
    };
    button_impl(ui, label, icon, active, enabled, colors, accessible)
}

/// Convenience icon-only square button (30 x 30) with a built-in hover tooltip.
pub fn icon_button(
    ui: &mut Ui,
    icon: Icon,
    tooltip: &str,
    active: bool,
    enabled: bool,
    colors: &ThemeColors,
) -> Response {
    let accessible = if tooltip.is_empty() {
        icon.name()
    } else {
        tooltip
    };
    let response = button_impl(ui, "", Some(icon), active, enabled, colors, accessible);
    if tooltip.is_empty() {
        response
    } else {
        response.on_hover_text(tooltip)
    }
}

fn button_impl(
    ui: &mut Ui,
    label: &str,
    icon: Option<Icon>,
    active: bool,
    enabled: bool,
    colors: &ThemeColors,
    accessible_label: &str,
) -> Response {
    let effective = enabled && ui.is_enabled();
    let painter = ui.painter();
    let galley = if label.is_empty() {
        None
    } else {
        Some(painter.layout_no_wrap(
            label.to_owned(),
            FontId::proportional(BUTTON_FONT_SIZE),
            Color32::PLACEHOLDER,
        ))
    };
    let text_size = galley.as_ref().map_or(Vec2::ZERO, |g| g.size());
    let labelled = !label.is_empty();
    let width = if labelled {
        let leading = 2.0 * BUTTON_PAD_X
            + if icon.is_some() {
                ICON_SIZE + ICON_GAP
            } else {
                0.0
            };
        (leading + text_size.x).ceil().max(BUTTON_HEIGHT)
    } else {
        BUTTON_HEIGHT
    };

    // Disabled buttons deliberately use Sense::hover: they cannot click, but
    // the returned Response remains tooltip-capable through on_hover_text.
    let sense = if effective {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, BUTTON_HEIGHT), sense);
    let hover = if effective {
        ui.ctx()
            .animate_bool_with_time(response.id.with("hover"), response.hovered(), HOVER_TIME)
    } else {
        0.0
    };
    let pressed = effective && response.is_pointer_button_down_on();
    let (fill, border, ink) = button_palette(colors, active, effective, hover, pressed);
    let radius = CornerRadius::same(BUTTON_RADIUS);
    let painter = ui.painter();
    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(rect, radius, border, StrokeKind::Inside);

    let icon_width = if icon.is_some() { ICON_SIZE } else { 0.0 };
    let gap = if icon.is_some() && labelled {
        ICON_GAP
    } else {
        0.0
    };
    let content_left = rect.center().x - (icon_width + gap + text_size.x) * 0.5;
    if let Some(icon) = icon {
        let icon_rect = Rect::from_min_size(
            Pos2::new(content_left, rect.center().y - ICON_SIZE * 0.5),
            Vec2::splat(ICON_SIZE),
        );
        paint_icon(painter, icon_rect, icon, ink, ICON_STROKE);
    }
    if let Some(galley) = galley {
        painter.galley(
            Pos2::new(
                content_left + icon_width + gap,
                rect.center().y - text_size.y * 0.5,
            ),
            galley,
            ink,
        );
    }
    if effective && response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            effective,
            active && effective,
            accessible_label,
        )
    });
    response
}

/// Wraps a row of controls in a subtle, raised, rounded toolbar capsule.
///
/// The capsule is measured on its first pass (egui's multi-pass layout) and
/// its size cached, so it wraps as a single unit inside `ui.horizontal_wrapped`
/// without splitting its children across rows.
pub fn group<R>(ui: &mut Ui, colors: &ThemeColors, add: impl FnOnce(&mut Ui) -> R) -> R {
    let group_id = ui.make_persistent_id(("ui_kit::group", ui.next_auto_id()));
    ui.skip_ahead_auto_ids(1);
    let Some(size) = ui
        .ctx()
        .data_mut(|data| data.get_persisted::<Vec2>(group_id))
    else {
        // First sight of this group: measure its natural one-row width without
        // painting or interacting, then ask egui to run the pass again.
        let mut probe = ui.new_child(
            egui::UiBuilder::new()
                .layout(egui::Layout::left_to_right(egui::Align::Center))
                .sizing_pass()
                .invisible(),
        );
        let measured = group_frame(&mut probe, colors, add);
        let bounds = probe.min_rect().size();
        let size = Vec2::new(bounds.x.ceil(), bounds.y.ceil());
        ui.skip_ahead_auto_ids(1); // mirror the slot that the real placement below allocates
        ui.ctx()
            .data_mut(|data| data.insert_persisted(group_id, size));
        ui.ctx()
            .request_discard("ui_kit::group measured its natural width");
        return measured.inner;
    };
    // Allocate a plain leaf cell first: this is what lets horizontal_wrapped
    // move the whole capsule to the next row. The frame then paints inside it.
    let (rect, _slot) = ui.allocate_exact_size(size, Sense::hover());
    let mut content = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let frame = group_frame(&mut content, colors, add);
    let actual = frame.response.rect.size();
    let normalized = Vec2::new(actual.x.ceil(), actual.y.ceil());
    if normalized != size {
        // Contents changed size (for example a localized label): remember it
        // for the next frame. The current frame still paints the whole frame.
        ui.ctx()
            .data_mut(|data| data.insert_persisted(group_id, normalized));
        ui.ctx().request_repaint();
    }
    frame.inner
}

fn group_frame<R>(
    ui: &mut Ui,
    colors: &ThemeColors,
    add: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<R> {
    let fill = rgb(mix_rgb(colors.chrome, colors.card, 0.55));
    let border = ThemeColors::with_alpha(colors.muted, 40);
    egui::Frame::NONE
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(11.0)
        .inner_margin(egui::Margin::symmetric(4, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                add(ui)
            })
            .inner
        })
}

/// Compact vertical rule (8 x 22 pt cell, 1 pt line) for separating toolbar groups.
#[allow(dead_code)]
pub fn divider(ui: &mut Ui, colors: &ThemeColors) {
    let (rect, _) = ui.allocate_exact_size(DIVIDER_SIZE, Sense::hover());
    let painter = ui.painter();
    let x = painter.round_to_pixel_center(rect.center().x);
    let stroke = Stroke::new(1.0_f32, ThemeColors::with_alpha(colors.muted, 72));
    painter.vline(x, rect.y_range(), stroke);
}

// ---------------------------------------------------------------------------
// Vector icons
// ---------------------------------------------------------------------------

/// Draw one crisp line-art icon inside `rect`.
///
/// Geometry is authored on a 16 x 16 grid and centred in the largest square
/// inside `rect`. `stroke` is the nominal stroke in points at 16 pt and scales
/// with the icon, so the default 1.6 pt stays balanced at larger sizes.
pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32, stroke: f32) {
    let side = rect.width().min(rect.height());
    if !side.is_finite() || side <= 0.0 {
        return;
    }
    let scale = side / 16.0;
    let nominal = if stroke.is_finite() && stroke > 0.0 {
        stroke
    } else {
        ICON_STROKE
    };
    let width = nominal * scale;
    if !width.is_finite() || width <= 0.0 {
        return;
    }
    let k = Pen {
        painter,
        origin: rect.center() - Vec2::splat(side * 0.5),
        scale,
        width,
        color,
    };
    paint_icon_art(&k, icon);
}

/// A tiny scaled pen: all coordinates below are in the 16 x 16 icon grid.
struct Pen<'a> {
    painter: &'a Painter,
    origin: Pos2,
    scale: f32,
    width: f32,
    color: Color32,
}

impl Pen<'_> {
    #[inline]
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.origin + Vec2::new(x * self.scale, y * self.scale)
    }
    #[inline]
    fn stroke(&self) -> Stroke {
        Stroke::new(self.width, self.color)
    }
    #[inline]
    fn line(&self, a: (f32, f32), b: (f32, f32)) {
        self.painter
            .line_segment([self.at(a.0, a.1), self.at(b.0, b.1)], self.stroke());
    }
    fn path(&self, points: &[(f32, f32)]) {
        let points = points
            .iter()
            .map(|&(x, y)| self.at(x, y))
            .collect::<Vec<_>>();
        self.painter.line(points, self.stroke());
    }
    fn closed(&self, points: &[(f32, f32)]) {
        let mut points = points
            .iter()
            .map(|&(x, y)| self.at(x, y))
            .collect::<Vec<_>>();
        if let Some(&first) = points.first() {
            points.push(first);
            self.painter.line(points, self.stroke());
        }
    }
    #[inline]
    fn ring(&self, cx: f32, cy: f32, radius: f32) {
        self.painter
            .circle_stroke(self.at(cx, cy), radius * self.scale, self.stroke());
    }
    #[inline]
    fn dot(&self, cx: f32, cy: f32, radius: f32) {
        self.painter
            .circle_filled(self.at(cx, cy), radius * self.scale, self.color);
    }
    fn rrect(&self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        let rect = Rect::from_min_max(self.at(x0, y0), self.at(x1, y1));
        let radius = (radius * self.scale).round().clamp(0.0, 255.0) as u8;
        self.painter.rect_stroke(
            rect,
            CornerRadius::same(radius),
            self.stroke(),
            StrokeKind::Middle,
        );
    }
    fn fill_rrect(&self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        let rect = Rect::from_min_max(self.at(x0, y0), self.at(x1, y1));
        let radius = (radius * self.scale).round().clamp(0.0, 255.0) as u8;
        self.painter
            .rect_filled(rect, CornerRadius::same(radius), self.color);
    }
    fn fill_convex(&self, points: &[(f32, f32)]) {
        let points = points
            .iter()
            .map(|&(x, y)| self.at(x, y))
            .collect::<Vec<_>>();
        self.painter
            .add(Shape::convex_polygon(points, self.color, Stroke::NONE));
    }
}

/// Points on a circular arc in screen coordinates (degrees, y down, inclusive).
fn arc_points(cx: f32, cy: f32, radius: f32, from_deg: f32, to_deg: f32) -> Vec<(f32, f32)> {
    let sweep = to_deg - from_deg;
    let steps = ((sweep.abs() / 12.0).ceil() as usize).max(2);
    (0..=steps)
        .map(|i| {
            let angle = (from_deg + sweep * i as f32 / steps as f32).to_radians();
            (cx + radius * angle.cos(), cy + radius * angle.sin())
        })
        .collect()
}

fn paint_icon_art(k: &Pen<'_>, icon: Icon) {
    match icon {
        Icon::Open => {
            // An open book: two gently arched pages meeting at the gutter.
            k.path(&[
                (8.0, 4.4),
                (7.0, 3.5),
                (5.4, 3.0),
                (2.0, 3.2),
                (2.0, 12.3),
                (5.4, 12.2),
                (7.0, 12.6),
                (8.0, 13.3),
            ]);
            k.path(&[
                (8.0, 4.4),
                (9.0, 3.5),
                (10.6, 3.0),
                (14.0, 3.2),
                (14.0, 12.3),
                (10.6, 12.2),
                (9.0, 12.6),
                (8.0, 13.3),
            ]);
            k.line((8.0, 4.4), (8.0, 13.3));
        }
        Icon::ChevronLeft => k.path(&[(10.0, 3.3), (5.4, 8.0), (10.0, 12.7)]),
        Icon::ChevronRight => k.path(&[(6.0, 3.3), (10.6, 8.0), (6.0, 12.7)]),
        Icon::Minus => k.line((3.3, 8.0), (12.7, 8.0)),
        Icon::Plus => {
            k.line((3.2, 8.0), (12.8, 8.0));
            k.line((8.0, 3.2), (8.0, 12.8));
        }
        Icon::Search => {
            k.ring(7.0, 7.0, 4.1);
            k.line((10.0, 10.0), (13.3, 13.3));
        }
        Icon::Scrubber => {
            // A vertical scrollbar track with a filled thumb near the top.
            k.rrect(5.4, 1.8, 10.6, 14.2, 2.6);
            k.fill_rrect(6.9, 3.85, 9.1, 9.25, 1.1);
        }
        Icon::Fullscreen => {
            // Four outward-facing corner brackets.
            k.path(&[(3.0, 6.4), (3.0, 3.0), (6.4, 3.0)]);
            k.path(&[(9.6, 3.0), (13.0, 3.0), (13.0, 6.4)]);
            k.path(&[(13.0, 9.6), (13.0, 13.0), (9.6, 13.0)]);
            k.path(&[(6.4, 13.0), (3.0, 13.0), (3.0, 9.6)]);
        }
        Icon::ExitFullscreen => {
            // Four arrows travelling from the corners toward the centre.
            k.line((2.7, 2.7), (6.35, 6.35));
            k.path(&[(3.75, 6.35), (6.35, 6.35), (6.35, 3.75)]);
            k.line((13.3, 2.7), (9.65, 6.35));
            k.path(&[(12.25, 6.35), (9.65, 6.35), (9.65, 3.75)]);
            k.line((13.3, 13.3), (9.65, 9.65));
            k.path(&[(9.65, 12.25), (9.65, 9.65), (12.25, 9.65)]);
            k.line((2.7, 13.3), (6.35, 9.65));
            k.path(&[(3.75, 9.65), (6.35, 9.65), (6.35, 12.25)]);
        }
        Icon::CollapseUp => {
            // Arrow pointing up toward a top rail.
            k.line((3.3, 3.4), (12.7, 3.4));
            k.path(&[(4.2, 12.4), (8.0, 8.6), (11.8, 12.4)]);
        }
        Icon::CollapseDown => {
            // Arrow pointing down toward a bottom rail.
            k.path(&[(4.2, 3.6), (8.0, 7.4), (11.8, 3.6)]);
            k.line((3.3, 12.6), (12.7, 12.6));
        }
        Icon::Library => {
            // Two upright spines and a leaning one on a shelf.
            k.rrect(2.0, 4.9, 4.6, 12.45, 0.9);
            k.rrect(5.5, 2.35, 8.1, 12.45, 0.9);
            let (sin, cos) = 11.5_f32.to_radians().sin_cos();
            let (bx, by, half_width, height) = (12.65, 12.55, 1.25, 8.6);
            let bottom_left = (bx - 2.0 * half_width * cos, by - 2.0 * half_width * sin);
            let top_right = (bx + height * sin, by - height * cos);
            let top_left = (
                top_right.0 - 2.0 * half_width * cos,
                top_right.1 - 2.0 * half_width * sin,
            );
            k.closed(&[bottom_left, (bx, by), top_right, top_left]);
            k.line((1.8, 13.45), (14.2, 13.45));
        }
        Icon::Settings => {
            // Three horizontal mixer rails with vertical handles.
            for (rail_y, knob_x) in [(4.2, 5.5), (8.0, 10.3), (11.8, 6.8)] {
                k.line((2.1, rail_y), (13.9, rail_y));
                k.line((knob_x, rail_y - 1.75), (knob_x, rail_y + 1.75));
            }
        }
        Icon::TextSettings => {
            // Vector "Aa": a capital A built from three strokes and a large,
            // single-storey "a" whose stem overlaps the bowl.
            k.path(&[(1.55, 12.8), (4.25, 3.1), (6.95, 12.8)]);
            k.line((2.39, 9.8), (6.11, 9.8));
            k.ring(11.55, 10.35, 2.0);
            k.line((13.75, 7.9), (13.75, 12.85));
            k.path(&[(13.75, 12.85), (14.1, 12.85), (14.35, 12.55)]);
        }
        Icon::Help => {
            // A vector question hook and dot inside a ring.
            let mut hook = arc_points(8.0, 6.25, 2.05, 200.0, 410.0);
            hook.push((8.0, 8.93));
            hook.push((8.0, 9.65));
            k.path(&hook);
            k.dot(8.0, 11.88, 0.95);
            k.ring(8.0, 8.0, 6.05);
        }
        Icon::Close => {
            k.line((3.6, 3.6), (12.4, 12.4));
            k.line((12.4, 3.6), (3.6, 12.4));
        }
        Icon::Single => {
            // One sheet with a folded corner and two text rules.
            k.closed(&[
                (3.4, 2.2),
                (8.9, 2.2),
                (12.6, 5.9),
                (12.6, 13.5),
                (3.4, 13.5),
            ]);
            k.path(&[(8.9, 2.2), (8.9, 5.9), (12.6, 5.9)]);
            k.line((5.5, 8.4), (10.5, 8.4));
            k.line((5.5, 10.7), (9.0, 10.7));
        }
        Icon::Scroll => {
            // A cascading stack of two pages; the rear sheet is drawn only
            // where the front sheet does not cover it.
            k.path(&[
                (6.6, 5.5),
                (6.6, 1.9),
                (13.4, 1.9),
                (13.4, 10.5),
                (9.4, 10.5),
            ]);
            k.rrect(2.6, 5.5, 9.4, 14.1, 1.15);
            k.line((4.5, 8.2), (7.6, 8.2));
            k.line((4.5, 10.7), (6.7, 10.7));
        }
        Icon::Flow => {
            // A page divided into three parallel text columns.
            k.rrect(1.9, 2.2, 14.1, 13.8, 2.0);
            k.line((6.0, 4.2), (6.0, 11.8));
            k.line((10.0, 4.2), (10.0, 11.8));
        }
        Icon::FitWidth => {
            k.line((3.0, 8.0), (13.0, 8.0));
            k.path(&[(5.4, 5.4), (3.0, 8.0), (5.4, 10.6)]);
            k.path(&[(10.6, 5.4), (13.0, 8.0), (10.6, 10.6)]);
        }
        Icon::FitPage => {
            // A rounded viewport with four inward corner marks.
            k.rrect(1.9, 2.2, 14.1, 13.8, 2.0);
            k.path(&[(4.6, 6.4), (4.6, 4.6), (6.4, 4.6)]);
            k.path(&[(9.6, 4.6), (11.4, 4.6), (11.4, 6.4)]);
            k.path(&[(11.4, 9.6), (11.4, 11.4), (9.6, 11.4)]);
            k.path(&[(6.4, 11.4), (4.6, 11.4), (4.6, 9.6)]);
        }
        Icon::Reset => {
            // Clockwise circular arrow with a filled tangent arrowhead.
            let arc = arc_points(8.0, 8.05, 4.9, 38.0, 310.0);
            let end = *arc.last().expect("arc has points");
            let tangent = 40.0_f32.to_radians();
            let (tx, ty) = (tangent.cos(), tangent.sin());
            let (nx, ny) = (-ty, tx);
            let base = (end.0 - tx * 0.25, end.1 - ty * 0.25);
            k.path(&arc);
            k.fill_convex(&[
                (end.0 + tx * 2.65, end.1 + ty * 2.65),
                (base.0 - nx * 2.05, base.1 - ny * 2.05),
                (base.0 + nx * 2.05, base.1 + ny * 2.05),
            ]);
        }
        Icon::Contents => {
            // Three bulleted list rows.
            for y in [4.2, 8.0, 11.8] {
                k.dot(3.1, y, 1.05);
                k.line((6.1, y), (13.8, y));
            }
        }
        Icon::Notes => {
            // A diagonal pencil with shoulder and eraser bands.
            let d = std::f32::consts::FRAC_1_SQRT_2;
            let w = 1.8;
            let tip = (2.35, 13.65);
            let shoulder = (tip.0 + 2.1 * d, tip.1 - 2.1 * d);
            let end = (11.95, 4.05);
            let s1 = (shoulder.0 + w * d, shoulder.1 + w * d);
            let s2 = (shoulder.0 - w * d, shoulder.1 - w * d);
            let e1 = (end.0 + w * d, end.1 + w * d);
            let e2 = (end.0 - w * d, end.1 - w * d);
            let cap = (end.0 - 2.35 * d, end.1 + 2.35 * d);
            k.closed(&[tip, s1, e1, e2, s2]);
            k.line(s1, s2);
            k.line(
                (cap.0 + w * d, cap.1 + w * d),
                (cap.0 - w * d, cap.1 - w * d),
            );
        }
        Icon::Bookmarks => k.closed(&[
            (3.8, 2.4),
            (12.2, 2.4),
            (12.2, 13.65),
            (8.0, 10.65),
            (3.8, 13.65),
        ]),
        Icon::Book => {
            // A closed hardback: cover, spine groove and two cover rules.
            k.rrect(2.9, 1.9, 13.1, 14.1, 1.6);
            k.line((5.9, 2.15), (5.9, 13.85));
            k.line((8.2, 5.8), (11.2, 5.8));
            k.line((8.2, 8.0), (10.5, 8.0));
        }
        Icon::Folder => k.closed(&[
            (2.1, 4.2),
            (6.0, 4.2),
            (7.6, 5.9),
            (13.9, 5.9),
            (13.9, 13.0),
            (2.1, 13.0),
        ]),
        Icon::Check => k.path(&[(3.0, 8.4), (6.4, 11.8), (13.2, 4.6)]),
        Icon::Pan => {
            // Four-way move arrows: drag the page around when Pan mode is on.
            k.line((8.0, 2.3), (8.0, 13.7));
            k.line((2.3, 8.0), (13.7, 8.0));
            k.path(&[(6.0, 4.3), (8.0, 2.3), (10.0, 4.3)]);
            k.path(&[(6.0, 11.7), (8.0, 13.7), (10.0, 11.7)]);
            k.path(&[(4.3, 6.0), (2.3, 8.0), (4.3, 10.0)]);
            k.path(&[(11.7, 6.0), (13.7, 8.0), (11.7, 10.0)]);
        }
        Icon::Highlighter => {
            // A chisel-tip marker leaning across a short highlight stroke.
            k.closed(&[(2.7, 9.9), (8.8, 3.8), (12.2, 7.2), (6.1, 13.3)]);
            k.line((9.4, 4.6), (11.4, 6.6));
            k.line((2.7, 9.9), (6.1, 13.3));
            k.line((9.0, 13.6), (14.0, 13.6));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemePreset;
    use eframe::egui::{Context, Event, FullOutput, Modifiers, PointerButton, RawInput, Shape};

    /// Headless egui driver with a synthetic 60 Hz clock and a fixed 900 x 700 screen.
    struct TestCtx {
        ctx: Context,
        time: f64,
    }

    impl TestCtx {
        fn new() -> Self {
            Self {
                ctx: Context::default(),
                time: 0.0,
            }
        }

        /// Runs one frame. `Context::run` invokes `add` twice when a group
        /// measures its first-pass width; the final pass supplies the result.
        fn run<R>(
            &mut self,
            events: Vec<Event>,
            mut add: impl FnMut(&mut Ui) -> R,
        ) -> (R, FullOutput) {
            self.time += 1.0 / 60.0;
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 700.0)));
            let raw = RawInput {
                screen_rect,
                time: Some(self.time),
                predicted_dt: 1.0 / 60.0,
                events,
                ..Default::default()
            };
            let mut result = None;
            let full = self.ctx.run(raw, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| result = Some(add(ui)));
            });
            (result.expect("UI closure ran"), full)
        }
    }

    fn primary(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::default(),
        }
    }

    fn painted_text(full: &FullOutput) -> String {
        fn walk(shape: &Shape, out: &mut String) {
            match shape {
                Shape::Text(text) => {
                    out.push_str(text.galley.text());
                    out.push(' ');
                }
                Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, out)),
                _ => {}
            }
        }
        let mut out = String::new();
        for clipped in &full.shapes {
            walk(&clipped.shape, &mut out);
        }
        out
    }

    fn custom_palette(accent: [u8; 3]) -> ThemeColors {
        ThemeColors {
            app_bg: [20, 35, 40],
            chrome: [26, 43, 49],
            card: [40, 62, 69],
            text: [231, 241, 235],
            muted: [155, 180, 169],
            accent,
            paper: [250, 248, 235],
            ink: [30, 40, 38],
        }
    }

    #[test]
    fn active_ink_and_disabled_states_are_legible() {
        for preset in ThemePreset::ALL {
            let c = ThemeColors::preset(preset);
            let (fill, border, ink) = button_palette(&c, true, true, 0.0, false);
            let [r, g, b, _] = ink.to_srgba_unmultiplied();
            let ratio = contrast_ratio(c.accent, [r, g, b]);
            assert_eq!((fill, ink), (rgb(c.accent), accent_ink(c.accent)));
            assert!(
                ratio >= 4.5,
                "{} active ink contrast {ratio:.2}",
                preset.label()
            );
            assert!(border.width >= 1.0 && border.color != Color32::TRANSPARENT);
            let (dis_fill, _, dis_ink) = button_palette(&c, true, false, 1.0, true);
            assert!(dis_fill != fill && dis_ink == rgb(c.muted) && dis_ink != rgb(c.text));
            let (hot_fill, hot_border, _) = button_palette(&c, false, true, 1.0, false);
            let (idle_fill, idle_border, _) = button_palette(&c, false, true, 0.0, false);
            assert!(hot_fill != idle_fill && hot_border.color.a() > idle_border.color.a());
            let (pressed_fill, _, pressed_ink) = button_palette(&c, false, true, 0.0, true);
            assert_eq!((pressed_fill, pressed_ink), (fill, ink));
        }
        let presets = [
            (ThemePreset::Day, Color32::WHITE),
            (ThemePreset::LightSepia, Color32::WHITE),
            (ThemePreset::Night, Color32::BLACK),
            (ThemePreset::DarkSepia, Color32::BLACK),
        ];
        for (preset, expected) in presets {
            assert_eq!(
                accent_ink(ThemeColors::preset(preset).accent),
                expected,
                "{} ink",
                preset.label()
            );
        }
        for v in (0..=255).step_by(3) {
            let [r, g, b, _] = accent_ink([v, v, v]).to_srgba_unmultiplied();
            assert!(
                contrast_ratio([v, v, v], [r, g, b]) >= 4.5,
                "mid-grey custom accent {v}"
            );
        }
    }

    #[test]
    fn button_dimensions_follow_label_icon_and_toolbar_height() {
        let colors = ThemeColors::preset(ThemePreset::Day);
        let mut t = TestCtx::new();
        let (m, _) = t.run(vec![], |ui| {
            let font = FontId::proportional(BUTTON_FONT_SIZE);
            let label = ui
                .painter()
                .layout_no_wrap("Bookmarks".to_owned(), font.clone(), Color32::BLACK)
                .size()
                .x;
            let tiny_label = ui
                .painter()
                .layout_no_wrap("I".to_owned(), font, Color32::BLACK)
                .size()
                .x;
            let plain = button(ui, "Bookmarks", None, false, true, &colors).rect;
            let with_icon =
                button(ui, "Bookmarks", Some(Icon::Bookmarks), false, true, &colors).rect;
            let active = button(ui, "Bookmarks", Some(Icon::Bookmarks), true, true, &colors).rect;
            let disabled = button(
                ui,
                "Bookmarks",
                Some(Icon::Bookmarks),
                false,
                false,
                &colors,
            )
            .rect;
            let tiny = button(ui, "I", None, false, true, &colors).rect;
            let square = icon_button(ui, Icon::Search, "Search", false, true, &colors).rect;
            let text_active = button(ui, "Bookmarks", None, true, true, &colors).rect;
            (
                label,
                tiny_label,
                plain,
                with_icon,
                active,
                disabled,
                tiny,
                square,
                text_active,
            )
        });
        let (label, tiny_label, plain, with_icon, active, disabled, tiny, square, text_active) = m;
        for rect in [
            plain,
            with_icon,
            active,
            disabled,
            tiny,
            square,
            text_active,
        ] {
            assert!(
                rect.height() >= BUTTON_HEIGHT - 0.01 && rect.height() <= BUTTON_HEIGHT + 0.01,
                "height {rect:?}"
            );
            assert!(rect.width() >= BUTTON_HEIGHT - 0.01, "width {rect:?}");
        }
        assert!(
            square.width() <= 30.01 && square.height() <= 30.01,
            "icon-only square {square:?}"
        );
        assert!(plain.width() >= label + 2.0 * BUTTON_PAD_X - 0.01 && plain.width() > label);
        assert!(with_icon.width() >= label + 2.0 * BUTTON_PAD_X + ICON_SIZE + ICON_GAP - 0.01);
        assert!(
            with_icon.width() > plain.width() + ICON_SIZE,
            "the icon adds its own width"
        );
        assert!(
            tiny_label < BUTTON_HEIGHT - 2.0 * BUTTON_PAD_X
                && tiny.width() >= BUTTON_HEIGHT
                && tiny.width() < plain.width()
        );
        assert_eq!(
            active.size(),
            with_icon.size(),
            "activating must not change the button size"
        );
        assert_eq!(
            disabled.size(),
            with_icon.size(),
            "disabling must not change the button size"
        );
        assert_eq!(
            text_active.width(),
            plain.width(),
            "text-only width is stable across states"
        );
    }

    #[test]
    fn pointer_clicks_only_enabled_buttons_and_hover_sets_hand_cursor() {
        for (enabled, active) in [(true, false), (true, true), (false, false), (false, true)] {
            let colors = ThemeColors::preset(ThemePreset::Night);
            let mut t = TestCtx::new();
            let mut draw =
                |ui: &mut Ui| button(ui, "Probe", Some(Icon::Check), active, enabled, &colors);
            let (first, _) = t.run(vec![], &mut draw);
            let target = first.rect.center();
            let (hovered, output) = t.run(vec![Event::PointerMoved(target)], &mut draw);
            assert!(hovered.hovered(), "enabled={enabled} active={active}");
            assert_eq!(
                output.platform_output.cursor_icon,
                if enabled {
                    CursorIcon::PointingHand
                } else {
                    CursorIcon::Default
                }
            );
            let (down, _) = t.run(vec![primary(target, true)], &mut draw);
            assert!(!down.clicked());
            assert_eq!(down.is_pointer_button_down_on(), enabled);
            let (up, _) = t.run(vec![primary(target, false)], &mut draw);
            assert_eq!(up.clicked(), enabled, "enabled={enabled} active={active}");
            assert!(
                !t.run(vec![], &mut draw).0.clicked(),
                "click is edge-triggered, not level-triggered"
            );
        }
        // A button inside a grouped capsule receives the click itself.
        let colors = ThemeColors::preset(ThemePreset::Day);
        let mut t = TestCtx::new();
        let mut draw = |ui: &mut Ui| {
            group(ui, &colors, |ui| {
                button(ui, "Grouped", Some(Icon::Check), false, true, &colors)
            })
        };
        let target = t.run(vec![], &mut draw).0.rect.center();
        let _ = t.run(vec![Event::PointerMoved(target)], &mut draw);
        let _ = t.run(vec![primary(target, true)], &mut draw);
        let (up, _) = t.run(vec![primary(target, false)], &mut draw);
        assert!(
            up.clicked(),
            "the capsule's layout slot must not intercept its children"
        );
    }

    #[test]
    fn icon_button_shows_builtin_tooltip_even_when_disabled() {
        for enabled in [true, false] {
            let colors = ThemeColors::preset(ThemePreset::Day);
            let mut t = TestCtx::new();
            let mut draw =
                |ui: &mut Ui| icon_button(ui, Icon::Help, "Open help", false, enabled, &colors);
            let target = t.run(vec![], &mut draw).0.rect.center();
            let _ = t.run(vec![Event::PointerMoved(target)], &mut draw);
            let shown =
                (0..50).any(|_| painted_text(&t.run(vec![], &mut draw).1).contains("Open help"));
            assert!(shown, "tooltip should appear for enabled={enabled}");
        }
    }

    #[test]
    fn paint_icon_paints_offscreen_and_ignores_degenerate_rects() {
        let ctx = Context::default();
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 420.0))),
            ..Default::default()
        };
        let full = ctx.run(raw, |ctx| {
            let layer =
                egui::LayerId::new(egui::Order::Foreground, egui::Id::new("ui_kit_icon_smoke"));
            let painter = Painter::new(
                ctx.clone(),
                layer,
                Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 420.0)),
            );
            for (i, &icon) in Icon::ALL.iter().enumerate() {
                let rect = Rect::from_min_size(
                    Pos2::new(8.0 + (i % 8) as f32 * 32.0, 8.0 + (i / 8) as f32 * 32.0),
                    Vec2::splat(24.0),
                );
                paint_icon(&painter, rect, icon, rgb([30, 40, 50]), 1.6);
            }
            let zero = Pos2::ZERO;
            let bad_rects = [
                Rect::NOTHING,
                Rect::from_min_size(zero, Vec2::ZERO),
                Rect::from_min_size(zero, Vec2::new(f32::NAN, 16.0)),
                Rect::from_min_size(zero, Vec2::new(f32::INFINITY, 16.0)),
                Rect::from_min_size(zero, Vec2::new(-8.0, 8.0)),
            ];
            for bad in bad_rects {
                for &icon in &Icon::ALL {
                    paint_icon(&painter, bad, icon, Color32::BLACK, 1.6);
                }
            }
            // Non-square, tiny, large and invalid stroke inputs stay well-behaved.
            for (x, size, icon, stroke) in [
                (8.0, Vec2::new(48.0, 24.0), Icon::Reset, 1.6),
                (80.0, Vec2::splat(64.0), Icon::Open, 0.0),
                (170.0, Vec2::splat(32.0), Icon::Help, f32::NAN),
                (230.0, Vec2::splat(32.0), Icon::Notes, -3.0),
                (290.0, Vec2::splat(1.0), Icon::Scrubber, 1.6),
                (330.0, Vec2::new(96.0, 96.0), Icon::Library, 1.6),
            ] {
                paint_icon(
                    &painter,
                    Rect::from_min_size(Pos2::new(x, 220.0), size),
                    icon,
                    rgb([90, 70, 50]),
                    stroke,
                );
            }
        });
        assert!(
            full.shapes.len() >= Icon::ALL.len(),
            "emitted shapes: {}",
            full.shapes.len()
        );
    }

    #[test]
    fn every_icon_and_state_paints_in_groups_across_all_themes() {
        let mut themes = ThemePreset::ALL
            .iter()
            .map(|&preset| (preset.label(), ThemeColors::preset(preset)))
            .collect::<Vec<_>>();
        themes.push(("Custom yellow", custom_palette([243, 201, 72])));
        themes.push(("Custom mid-grey", custom_palette([128, 128, 128])));
        for (name, colors) in themes {
            let mut t = TestCtx::new();
            let (groups_returned, full) = t.run(vec![], |ui| {
                let mut returned = 0usize;
                ui.horizontal_wrapped(|ui| {
                    for &icon in &Icon::ALL {
                        let ok = group(ui, &colors, |ui| {
                            for (active, enabled) in
                                [(false, true), (true, true), (false, false), (true, false)]
                            {
                                let _ =
                                    icon_button(ui, icon, icon.name(), active, enabled, &colors);
                                let _ =
                                    button(ui, icon.name(), Some(icon), active, enabled, &colors);
                            }
                            icon.name()
                        });
                        returned += usize::from(ok == icon.name());
                    }
                });
                returned
            });
            assert_eq!(
                groups_returned,
                Icon::ALL.len(),
                "{name}: group must return its closure value"
            );
            assert!(
                full.shapes.len() > 300,
                "{name}: expected plenty of painted shapes, got {}",
                full.shapes.len()
            );
            assert!(
                painted_text(&full).contains("Exit fullscreen"),
                "{name}: labelled buttons paint their labels"
            );
        }
    }

    #[test]
    fn capsules_wrap_as_whole_rows_and_keep_their_controls_aligned() {
        let colors = ThemeColors::preset(ThemePreset::Day);
        let mut t = TestCtx::new();
        let mut draw = |ui: &mut Ui| {
            ui.horizontal_wrapped(|ui| {
                (0..9)
                    .map(|_| {
                        group(ui, &colors, |ui| {
                            (0..4)
                                .map(|_| {
                                    icon_button(ui, Icon::Search, "Search", false, true, &colors)
                                        .rect
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .inner
        };
        let (rows, _) = t.run(vec![], &mut draw);
        assert_eq!(rows.len(), 9);
        assert!(
            rows.iter()
                .all(|g| g.len() == 4 && g.iter().all(|r| r.center().y == g[0].center().y)),
            "a capsule stays on one row"
        );
        let first_row_y = rows[0][0].center().y;
        let first_row = rows
            .iter()
            .filter(|g| g[0].center().y == first_row_y)
            .count();
        assert!(
            first_row >= 2 && first_row < rows.len(),
            "some, but not all, capsules share the first row ({first_row}/9)"
        );
        for g in &rows {
            assert!(
                g.iter().all(|r| r.right() <= 900.0),
                "capsule overflows the row: {:?}",
                g[3]
            );
            if g[0].center().y == first_row_y {
                assert_eq!(
                    g[0].top(),
                    rows[0][0].top(),
                    "same-row capsules share a top edge"
                );
            } else {
                assert_eq!(
                    g[0].top(),
                    rows[first_row][0].top(),
                    "wrapped capsules share the second row's top edge"
                );
                assert!(
                    g[0].top() > rows[0][0].bottom(),
                    "the wrapped row clears the first one"
                );
            }
        }
        assert_eq!(
            rows,
            t.run(vec![], &mut draw).0,
            "cached measurements keep the layout stable on later frames"
        );
    }

    /// Preview row used for the visual design pass: Open, page navigation,
    /// zoom field, search, text/settings, help and collapse. It also exercises
    /// a real nested `controls::zoom_field` inside a capsule.
    #[test]
    fn sample_toolbar_row_renders_in_every_theme() {
        for preset in ThemePreset::ALL {
            let colors = ThemeColors::preset(preset);
            let mut t = TestCtx::new();
            let mut zoom = 1.25_f32;
            let ((changed, groups_returned), full) = t.run(vec![], |ui| {
                let mut changed = false;
                let mut groups_returned = 0usize;
                ui.horizontal_wrapped(|ui| {
                    groups_returned += usize::from(
                        group(ui, &colors, |ui| {
                            let _ = button(ui, "Open", Some(Icon::Open), false, true, &colors)
                                .on_hover_text("Open a book");
                            let _ = icon_button(
                                ui,
                                Icon::ChevronLeft,
                                "Previous page",
                                false,
                                true,
                                &colors,
                            );
                            let _ = icon_button(
                                ui,
                                Icon::ChevronRight,
                                "Next page",
                                true,
                                true,
                                &colors,
                            );
                            "navigation"
                        }) == "navigation",
                    );
                    groups_returned += usize::from(group(ui, &colors, |ui| {
                        let _ = icon_button(ui, Icon::Minus, "Zoom out", false, true, &colors);
                        changed |= crate::controls::zoom_field(ui, &mut zoom);
                        let _ = icon_button(ui, Icon::Plus, "Zoom in", false, true, &colors);
                        true
                    }));
                    groups_returned += usize::from(group(ui, &colors, |ui| {
                        let _ = icon_button(ui, Icon::Search, "Search", false, true, &colors);
                        let _ = icon_button(
                            ui,
                            Icon::TextSettings,
                            "Text appearance",
                            false,
                            true,
                            &colors,
                        );
                        let _ = icon_button(ui, Icon::Settings, "Settings", false, true, &colors);
                        let _ = icon_button(ui, Icon::Help, "Help", false, true, &colors);
                        divider(ui, &colors);
                        let _ = icon_button(
                            ui,
                            Icon::CollapseUp,
                            "Collapse toolbar",
                            false,
                            true,
                            &colors,
                        );
                        true
                    }));
                });
                (changed, groups_returned)
            });
            let text = painted_text(&full);
            assert!(
                !changed && (zoom - 1.25).abs() < 1e-6,
                "{}: passive preview must not change zoom",
                preset.label()
            );
            assert_eq!(
                groups_returned,
                3,
                "{}: every group returned its value",
                preset.label()
            );
            assert!(
                full.shapes.len() > 40,
                "{}: expected painted controls, got {}",
                preset.label(),
                full.shapes.len()
            );
            assert!(
                text.contains("Open") && text.contains("125%"),
                "{}: labels and nested zoom field painted",
                preset.label()
            );
        }
    }
}
