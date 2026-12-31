//! Reusable, theme-aware reader controls.
//!
//! * [`zoom_field`] – compact, directly editable zoom percentage for the top bar.
//! * [`pages_dial`] – compact `− [ n ] + pages` stepper for pages per view.
//! * [`Scrubber`] – vertical page-scrubber overlay that only reacts to its thumb.
//! * [`paint_nav_button`] / [`nav_button_rects`] – chevron edge navigation buttons.
//!
//! The widgets only communicate through their return values, so `app.rs` owns
//! all document state. Nothing here allocates per frame beyond what egui itself
//! allocates for text layout and shapes.

use crate::theme::{self, ThemeColors};
use eframe::egui::{
    self, pos2, vec2, Color32, CornerRadius, CursorIcon, DragValue, FontId, Pos2, Rect, Sense,
    Stroke, StrokeKind, Ui, Vec2,
};

// ---------------------------------------------------------------------------
// Zoom field
// ---------------------------------------------------------------------------

/// Smallest supported zoom factor (1%).
pub const ZOOM_MIN: f32 = 0.01;
/// Largest supported zoom factor (51200%).
pub const ZOOM_MAX: f32 = 512.0;

const ZOOM_MIN_PERCENT: f64 = 1.0;
const ZOOM_MAX_PERCENT: f64 = 51_200.0;
const ZOOM_FIELD_SIZE: Vec2 = vec2(72.0, 24.0);
const ZOOM_TOOLTIP: &str = "Click to type a zoom percentage, then press Enter";

/// Integer percent formatter used while the zoom field is not being edited.
fn format_percent(value: f64, _decimals: std::ops::RangeInclusive<usize>) -> String {
    format!("{:.0}", value.round())
}

/// Parse typed zoom text into a finite percentage clamped to `[1, 51200]`.
///
/// Surrounding whitespace, inner whitespace and an optional trailing `%` are
/// accepted, as is the Unicode minus sign. Empty or non-numeric text and NaN
/// return `None`, which tells egui to keep the previous value.
fn parse_zoom_percent(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    let trimmed = trimmed.strip_suffix('%').unwrap_or(trimmed);
    let cleaned: String = trimmed
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if c == '−' { '-' } else { c })
        .collect();
    let value: f64 = cleaned.parse().ok()?;
    if value.is_nan() {
        return None;
    }
    Some(value.round().clamp(ZOOM_MIN_PERCENT, ZOOM_MAX_PERCENT))
}

/// Numeric, directly editable zoom percentage. Mutates `zoom` (factor) clamped
/// to `[0.01, 512.0]`. Returns `true` when the value changed.
///
/// The field is 72×24 pt and shows e.g. `125%`, rounding the factor to whole
/// percent. Click it to edit: the text is selected, type digits (optionally a
/// decimal point) and press Enter to commit. Escape cancels. Typed text is not
/// applied until Enter/focus loss, so intermediate digits never trigger huge
/// renders; dragging the value still updates live at 0.5% per point. Out-of-range
/// entries clamp to 1% or 51200%; empty, non-numeric and NaN entries keep the
/// old value. A non-finite or out-of-range input `zoom` is sanitised (NaN
/// becomes 100%) and reported as a change.
pub fn zoom_field(ui: &mut Ui, zoom: &mut f32) -> bool {
    let before = *zoom;
    let mut changed = false;

    // Keep the stored factor inside the supported range at all times.
    let safe = if before.is_finite() {
        before.clamp(ZOOM_MIN, ZOOM_MAX)
    } else {
        1.0
    };
    if safe != before {
        *zoom = safe;
        changed = true;
    }

    let shown = (safe as f64 * 100.0)
        .round()
        .clamp(ZOOM_MIN_PERCENT, ZOOM_MAX_PERCENT);
    let mut percent = shown;
    let response = ui
        .allocate_ui_with_layout(
            ZOOM_FIELD_SIZE,
            egui::Layout::centered_and_justified(egui::Direction::TopDown),
            |ui| {
                ui.style_mut().explanation_tooltips = false;
                ui.spacing_mut().interact_size = ZOOM_FIELD_SIZE;
                ui.spacing_mut().button_padding = vec2(6.0, 3.0);
                ui.add(
                    DragValue::new(&mut percent)
                        .range(ZOOM_MIN_PERCENT..=ZOOM_MAX_PERCENT)
                        .speed(0.5)
                        .fixed_decimals(0)
                        .suffix("%")
                        .update_while_editing(false)
                        .custom_formatter(format_percent)
                        .custom_parser(parse_zoom_percent),
                )
            },
        )
        .inner;
    let _ = response.on_hover_text(ZOOM_TOOLTIP);

    // `percent` only moves when the user dragged or committed typed text.
    // When it is unchanged, `zoom` is left at full precision (wheel zoom is
    // not quantised merely because the label rounds to whole percent).
    if percent != shown {
        let next = ((percent / 100.0) as f32).clamp(ZOOM_MIN, ZOOM_MAX);
        if next != *zoom {
            *zoom = next;
            changed = true;
        }
    }
    changed
}

// ---------------------------------------------------------------------------
// Pages-per-view dial
// ---------------------------------------------------------------------------

/// Fewest pages shown at once.
pub const PAGES_MIN: usize = 1;
/// Most pages shown at once.
pub const PAGES_MAX: usize = 8;

const PAGES_DIAL_SIZE: Vec2 = vec2(136.0, 24.0);
const PAGES_BUTTON_SIZE: Vec2 = vec2(24.0, 24.0);
const PAGES_VALUE_SIZE: Vec2 = vec2(34.0, 24.0);

/// Parse typed pages text into a whole number clamped to `[1, 8]`.
/// NaN, empty and non-numeric text return `None` (keep the old value).
fn parse_pages(text: &str) -> Option<f64> {
    let cleaned: String = text
        .trim()
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if c == '−' { '-' } else { c })
        .collect();
    let value: f64 = cleaned.parse().ok()?;
    if value.is_nan() {
        return None;
    }
    Some(value.round().clamp(PAGES_MIN as f64, PAGES_MAX as f64))
}

/// Bottom-right numeric dial/stepper for simultaneous pages, `1..=8`.
/// Returns `true` when the value changed.
///
/// Drawn as `−  [ 3 ]  +  pages` in a 24 pt tall row starting at the current
/// layout cursor. `−` and `+` stop at the bounds and dim when unavailable.
/// The number can be dragged (10 pt per unit) or clicked to type an exact
/// value; typed values clamp to `1..=8`, invalid input keeps the old value.
/// If `pages` arrives outside `1..=8` it is clamped in place and the clamp is
/// reported as a change.
pub fn pages_dial(ui: &mut Ui, pages: &mut usize) -> bool {
    pages_dial_labeled(ui, pages, "pages")
}

/// Like [`pages_dial`], with an editable trailing noun. The reader uses
/// `"columns"` in whole-screen Flow mode so the same bottom-right control
/// creates parallel text columns instead of pages there.
pub fn pages_dial_labeled(ui: &mut Ui, pages: &mut usize, noun: &str) -> bool {
    let before = *pages;
    let mut value = before.clamp(PAGES_MIN, PAGES_MAX);
    let noun_width = ui
        .painter()
        .layout_no_wrap(
            noun.to_owned(),
            FontId::proportional(11.0),
            ui.visuals().weak_text_color(),
        )
        .size()
        .x;
    let dial_size = vec2(PAGES_DIAL_SIZE.x - 36.0 + noun_width, PAGES_DIAL_SIZE.y);

    ui.allocate_ui_with_layout(
        dial_size,
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            ui.spacing_mut().button_padding = vec2(6.0, 3.0);

            let minus = ui
                .add_enabled(
                    value > PAGES_MIN,
                    egui::Button::new(egui::RichText::new("−").size(15.0))
                        .min_size(PAGES_BUTTON_SIZE),
                )
                .on_hover_text("Show one fewer at a time")
                .on_disabled_hover_text("At least one is always shown");
            if minus.clicked() && value > PAGES_MIN {
                value -= 1;
            }

            ui.style_mut().explanation_tooltips = false;
            ui.spacing_mut().interact_size = PAGES_VALUE_SIZE;
            let number = ui.add(
                DragValue::new(&mut value)
                    .range(PAGES_MIN..=PAGES_MAX)
                    .speed(0.1)
                    .fixed_decimals(0)
                    .update_while_editing(true)
                    .custom_formatter(format_percent)
                    .custom_parser(parse_pages),
            );
            let _ = number.on_hover_text(
                "Amount shown at once (1–8). Click to type a number, drag to adjust.",
            );

            let plus = ui
                .add_enabled(
                    value < PAGES_MAX,
                    egui::Button::new(egui::RichText::new("+").size(15.0))
                        .min_size(PAGES_BUTTON_SIZE),
                )
                .on_hover_text("Show one more at a time")
                .on_disabled_hover_text("At most eight can be shown at once");
            if plus.clicked() && value < PAGES_MAX {
                value += 1;
            }

            ui.label(
                egui::RichText::new(noun)
                    .size(11.0)
                    .color(ui.visuals().weak_text_color()),
            );
        },
    );

    let value = value.clamp(PAGES_MIN, PAGES_MAX);
    if value != before {
        *pages = value;
        true
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// Page scrubber
// ---------------------------------------------------------------------------

const TRACK_WIDTH: f32 = 8.0;
/// Gap between the track's right edge and `bounds.right()`.
const TRACK_RIGHT_INSET: f32 = 12.0;
/// The track spans the middle 80% of the viewer height.
const TRACK_END_INSET_FRACTION: f32 = 0.10;
const THUMB_SIZE: Vec2 = vec2(18.0, 34.0);
const COMPACT_THUMB_SIZE: Vec2 = vec2(14.0, 22.0);
/// Below this viewer height the smaller thumb is used.
const COMPACT_HEIGHT: f32 = 60.0;
const MIN_BOUNDS: f32 = 8.0;
/// Progress must move by more than this fraction before `changed` fires.
const PROGRESS_EPSILON: f32 = 1e-4;

/// Result of one [`Scrubber::show`] frame.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub struct ScrubberOutput {
    /// Progress changed this frame (apply `value`).
    pub changed: bool,
    /// Clamped progress `0..=1`; the dragged-to value while dragging.
    pub value: f32,
    /// Dragging, or the primary button is pressing/holding the thumb.
    pub active: bool,
    /// The pointer is hovering the thumb.
    pub hovered_thumb: bool,
}

/// Stateful vertical page scrubber. Call [`Scrubber::show`] every frame the
/// overlay is visible.
#[derive(Default, Clone, Debug)]
pub struct Scrubber {
    dragging: bool,
    /// `pointer.y - thumb_center_y` captured when the press started.
    grab_offset: f32,
    /// Widget id that owns the in-flight drag.
    active_id: Option<egui::Id>,
    /// Last progress handed to the caller during the current drag, so holding
    /// still never reports a spurious change even if the parent quantises.
    last_value: f32,
}

#[inline]
fn clamp_progress(progress: f32) -> f32 {
    if progress.is_nan() {
        0.0
    } else {
        progress.clamp(0.0, 1.0)
    }
}

/// Thumb dimensions for `bounds` and its track; always fits inside the track.
fn thumb_size(bounds: Rect, track: Rect) -> Vec2 {
    let base = if bounds.height() < COMPACT_HEIGHT {
        COMPACT_THUMB_SIZE
    } else {
        THUMB_SIZE
    };
    vec2(
        base.x.min(bounds.width().max(0.0)),
        base.y.min(track.height().max(0.0)),
    )
}

/// New progress for a drag at `pointer_y`.
///
/// `grab_offset` is where on the thumb the drag started
/// (`press_y - thumb_center_y`), so the thumb never jumps when grabbed.
/// Returns `None` when the track is too short to travel (degenerate bounds).
fn drag_to_progress(bounds: Rect, thumb_h: f32, pointer_y: f32, grab_offset: f32) -> Option<f32> {
    let track = Scrubber::track_rect(bounds);
    let travel = track.height() - thumb_h;
    if travel <= 0.01 {
        return None;
    }
    let t = (pointer_y - grab_offset - track.top() - thumb_h * 0.5) / travel;
    Some(clamp_progress(t))
}

impl Scrubber {
    pub fn new() -> Self {
        Self::default()
    }

    /// Track geometry: a thin vertical rail near `bounds.right()`, inset 10%
    /// from the top and bottom. The rail covers
    /// `[right - 20, right - 12] × [top + 0.1·h, bottom - 0.1·h]`.
    pub fn track_rect(bounds: Rect) -> Rect {
        let inset = bounds.height().max(0.0) * TRACK_END_INSET_FRACTION;
        let right = bounds.right() - TRACK_RIGHT_INSET;
        Rect::from_min_max(
            pos2(right - TRACK_WIDTH, bounds.top() + inset),
            pos2(right, bounds.bottom() - inset),
        )
    }

    /// Where the thumb sits for `progress` inside `bounds`.
    ///
    /// At `0.0` the thumb's top touches the track top, at `1.0` its bottom
    /// touches the track bottom. NaN progress is treated as `0.0`; values
    /// outside `0..=1` are clamped. The thumb is 18×34 pt, or 14×22 pt when
    /// `bounds.height() < 60`.
    pub fn thumb_rect(&self, bounds: Rect, progress: f32) -> Rect {
        let track = Self::track_rect(bounds);
        let size = thumb_size(bounds, track);
        let travel = (track.height() - size.y).max(0.0);
        let top = track.top() + clamp_progress(progress) * travel;
        let cx = if bounds.width() >= size.x {
            track
                .center()
                .x
                .clamp(bounds.left() + size.x * 0.5, bounds.right() - size.x * 0.5)
        } else {
            bounds.center().x
        };
        Rect::from_min_size(pos2(cx - size.x * 0.5, top), size)
    }

    /// True while the thumb is being dragged.
    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    /// True if `pos` lies on the thumb for `progress` (use it in the parent to
    /// suppress page click/double-click handling near the thumb).
    pub fn hits_thumb(&self, bounds: Rect, progress: f32, pos: Pos2) -> bool {
        self.thumb_rect(bounds, progress).contains(pos)
    }

    fn stop(&mut self) {
        self.dragging = false;
        self.active_id = None;
    }

    /// Draw and interact with the scrubber within `bounds` (the viewer
    /// rectangle, logical points). `progress` is clamped to `0..=1` (NaN → 0).
    /// `bubble` is shown beside the thumb while hovered or active, e.g.
    /// `"Page 12 / 300"`.
    ///
    /// Only the thumb rectangle registers interaction. Pressing, clicking or
    /// dragging on the empty track does nothing, so wheel/drag gestures outside
    /// the thumb keep reaching the viewer. `value` is the new absolute progress
    /// while dragging; when `changed` is true, store `value` as the new progress.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        bounds: Rect,
        progress: f32,
        bubble: &str,
        colors: &ThemeColors,
    ) -> ScrubberOutput {
        let progress = clamp_progress(progress);
        let mut out = ScrubberOutput {
            changed: false,
            value: progress,
            active: false,
            hovered_thumb: false,
        };
        if bounds.width() < MIN_BOUNDS || bounds.height() < MIN_BOUNDS {
            self.stop();
            return out;
        }

        let id = ui.make_persistent_id("ketab-scrubber-thumb");
        let track = Self::track_rect(bounds);
        let thumb = self.thumb_rect(bounds, progress);
        let response = ui.interact(thumb, id, Sense::click_and_drag());
        let (primary_down, latest_pos, press_origin) = ui.input(|i| {
            (
                i.pointer.primary_down(),
                i.pointer.latest_pos(),
                i.pointer.press_origin(),
            )
        });
        // `is_pointer_button_down_on` is true from the press frame until the
        // release frame, and only when egui hit-tested the press on this widget.
        let held_on_thumb = response.is_pointer_button_down_on() && response.enabled();

        // A drag may only begin with a primary press that started on the thumb.
        if self.dragging && self.active_id != Some(id) {
            self.stop();
        }
        if !self.dragging && primary_down && held_on_thumb {
            if let Some(origin) = press_origin {
                if thumb.contains(origin) {
                    self.dragging = true;
                    self.active_id = Some(id);
                    self.grab_offset = origin.y - thumb.center().y;
                    self.last_value = progress;
                }
            }
        }
        // Release (or losing the interaction) always ends the drag.
        if self.dragging && !(primary_down && held_on_thumb) {
            self.stop();
        }

        if self.dragging {
            if let Some(pos) = latest_pos {
                if let Some(next) =
                    drag_to_progress(bounds, thumb.height(), pos.y, self.grab_offset)
                {
                    if (next - self.last_value).abs() > PROGRESS_EPSILON {
                        self.last_value = next;
                        out.changed = true;
                    }
                    out.value = next;
                }
            }
        }

        out.active = self.dragging;
        out.hovered_thumb = response.hovered();
        if self.dragging {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if out.hovered_thumb {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }

        self.paint(ui, bounds, track, &thumb, bubble, colors, &out);
        out
    }

    fn paint(
        &self,
        ui: &Ui,
        bounds: Rect,
        track: Rect,
        thumb: &Rect,
        bubble: &str,
        colors: &ThemeColors,
        out: &ScrubberOutput,
    ) {
        let painter = ui.painter().with_clip_rect(bounds);
        let dark = colors.is_dark();
        let lit = out.hovered_thumb || out.active;

        // Rail: translucent ink on light themes, translucent light on dark ones.
        let rail_alpha = match (dark, lit) {
            (true, true) => 68,
            (true, false) => 48,
            (false, true) => 60,
            (false, false) => 40,
        };
        let rail_rgb = if dark { colors.text } else { colors.ink };
        let rail_radius = (track.width().min(track.height()) * 0.5).max(0.0).round() as u8;
        painter.rect_filled(
            track,
            CornerRadius::same(rail_radius),
            ThemeColors::with_alpha(rail_rgb, rail_alpha),
        );

        if lit && !bubble.is_empty() {
            paint_scrubber_bubble(&painter, bounds, thumb, bubble, colors);
        }

        // Thumb: accent pill with a soft focus halo, drop shadow and grip mark.
        let radius = (thumb.width().min(thumb.height()) * 0.5).max(0.0).round() as u8;
        let corner = CornerRadius::same(radius);
        let accent = if lit {
            theme::mix_rgb(
                colors.accent,
                [255, 255, 255],
                if dark { 0.10 } else { 0.06 },
            )
        } else {
            colors.accent
        };
        if lit {
            painter.rect_filled(
                thumb.expand(3.0),
                CornerRadius::same(radius.saturating_add(3)),
                ThemeColors::with_alpha(colors.accent, if dark { 70 } else { 52 }),
            );
        }
        painter.rect_filled(
            thumb.translate(vec2(0.0, 1.5)).expand(1.0),
            CornerRadius::same(radius.saturating_add(1)),
            Color32::from_black_alpha(if dark { 96 } else { 42 }),
        );
        painter.rect_filled(*thumb, corner, ThemeColors::egui_color(accent));
        let outline = ThemeColors::with_alpha([255, 255, 255], if lit { 150 } else { 105 });
        painter.rect_stroke(
            *thumb,
            corner,
            Stroke::new(1.0_f32, outline),
            StrokeKind::Inside,
        );
        let grip_h = (thumb.height() * 0.30).clamp(4.0, 10.0);
        let grip_color = if theme::luma(accent) > 0.6 {
            ThemeColors::with_alpha([24, 22, 20], 150)
        } else {
            ThemeColors::with_alpha([255, 255, 255], 195)
        };
        painter.rect_filled(
            Rect::from_center_size(thumb.center(), vec2(2.0, grip_h)),
            CornerRadius::same(1),
            grip_color,
        );
    }
}

/// Rounded label bubble to the left of the thumb, clamped inside `bounds`.
fn paint_scrubber_bubble(
    painter: &egui::Painter,
    bounds: Rect,
    thumb: &Rect,
    bubble: &str,
    colors: &ThemeColors,
) {
    let dark = colors.is_dark();
    let text_color = ThemeColors::egui_color(colors.text);
    let galley = painter.layout_no_wrap(bubble.to_owned(), FontId::proportional(12.0), text_color);
    let padding = vec2(9.0, 5.0);
    let size = galley.size() + padding * 2.0;
    let margin = 4.0;
    let left_limit = bounds.left() + margin;
    let right_limit = (bounds.right() - margin - size.x).max(left_limit);
    let x = (thumb.left() - 10.0 - size.x).clamp(left_limit, right_limit);
    let top_limit = bounds.top() + margin;
    let bottom_limit = (bounds.bottom() - margin - size.y).max(top_limit);
    let y = (thumb.center().y - size.y * 0.5).clamp(top_limit, bottom_limit);
    let rect = Rect::from_min_size(pos2(x, y), size);

    let corner = CornerRadius::same(8);
    painter.rect_filled(
        rect.translate(vec2(0.0, 1.5)).expand(1.5),
        CornerRadius::same(9),
        Color32::from_black_alpha(if dark { 84 } else { 30 }),
    );
    painter.rect_filled(rect, corner, ThemeColors::with_alpha(colors.card, 245));
    painter.rect_stroke(
        rect,
        corner,
        Stroke::new(
            1.0_f32,
            ThemeColors::with_alpha(colors.accent, if dark { 115 } else { 85 }),
        ),
        StrokeKind::Inside,
    );
    painter.galley(rect.min + padding, galley, text_color);
}

// ---------------------------------------------------------------------------
// Edge navigation buttons
// ---------------------------------------------------------------------------

/// Preferred size of the edge page-turner buttons on regular windows.
const NAV_BUTTON_SIZE: Vec2 = vec2(54.0, 92.0);
/// Compact size used only on very narrow viewers where two regular buttons
/// plus their gutters would crowd the page.
const NAV_COMPACT_BUTTON_SIZE: Vec2 = vec2(44.0, 72.0);
/// Side inset of the two pills. Chosen so the right-hand button clears the
/// scrubber: the scrubber thumb covers at most `[right - 25, right - 7]`,
/// while the right button ends at `right - 30`.
const NAV_EDGE_INSET: f32 = 30.0;
/// Preferred clear space between the two pills when the viewer is narrow.
const NAV_MIN_GAP: f32 = 4.0;

/// Standard geometry for the two large edge navigation buttons inside a
/// viewer `bounds`: returns `(left/previous, right/next)`.
///
/// Each pill is 44×72 pt, vertically centred and inset 30 pt from its nearest
/// edge, so the pair is mirror-symmetric about the viewer centre. On viewers
/// at least 142 pt wide that full inset applies, and the right pill does not
/// overlap the scrubber's thumb or track. On narrower viewers the pills move
/// inward (and shrink if needed) to stay usable; they always stay inside
/// `bounds` and keep at least a 4 pt gap between them when
/// `bounds.width() >= 92` (at exactly 88 pt they touch edge to edge).
pub fn nav_button_rects(bounds: Rect) -> (Rect, Rect) {
    let preferred = if bounds.width() >= 420.0 {
        NAV_BUTTON_SIZE
    } else {
        NAV_COMPACT_BUTTON_SIZE
    };
    let w = preferred.x.min(bounds.width().max(0.0));
    let h = preferred.y.min(bounds.height().max(0.0));
    let spare = ((bounds.width() - 2.0 * w - NAV_MIN_GAP) * 0.5).max(0.0);
    let margin = NAV_EDGE_INSET.min(spare);
    let top = bounds.center().y - h * 0.5;
    let left = Rect::from_min_size(pos2(bounds.left() + margin, top), vec2(w, h));
    let right = Rect::from_min_size(pos2(bounds.right() - margin - w, top), vec2(w, h));
    (left, right)
}

/// Paint a translucent, frosted edge button with a chevron (no font glyphs).
///
/// `rect` is both the hit and paint rectangle; `right` selects the chevron
/// direction. The pill uses theme `chrome`/`text` when idle, theme `accent`
/// with a contrasting chevron when hovered, and a dimmed translucent style
/// when disabled (hover is ignored while disabled). Side-effect free apart
/// from adding shapes to `painter`.
pub fn paint_nav_button(
    painter: &egui::Painter,
    rect: Rect,
    right: bool,
    hovered: bool,
    enabled: bool,
    colors: &ThemeColors,
) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let dark = colors.is_dark();
    let hovered = hovered && enabled;
    let max_radius = rect.width().min(rect.height()) * 0.5;
    let radius = (rect.height() * 0.28)
        .clamp(6.0, 18.0)
        .min(max_radius)
        .max(0.0)
        .round() as u8;
    let corner = CornerRadius::same(radius);

    let (fill, border, glyph, shadow_alpha) = if !enabled {
        (
            ThemeColors::with_alpha(colors.chrome, if dark { 92 } else { 118 }),
            ThemeColors::with_alpha(colors.text, 22),
            ThemeColors::with_alpha(colors.muted, 120),
            18,
        )
    } else if hovered {
        let fg: [u8; 3] = if theme::luma(colors.accent) > 0.58 {
            [24, 22, 20]
        } else {
            [255, 255, 255]
        };
        (
            ThemeColors::with_alpha(colors.accent, 248),
            ThemeColors::with_alpha(colors.accent, 255),
            ThemeColors::egui_color(fg),
            72,
        )
    } else {
        (
            ThemeColors::with_alpha(colors.chrome, if dark { 208 } else { 224 }),
            ThemeColors::with_alpha(colors.text, if dark { 46 } else { 38 }),
            ThemeColors::egui_color(colors.text),
            if dark { 96 } else { 34 },
        )
    };

    if hovered {
        painter.rect_stroke(
            rect.expand(3.0),
            CornerRadius::same(radius.saturating_add(3)),
            Stroke::new(2.0_f32, ThemeColors::with_alpha(colors.accent, 70)),
            StrokeKind::Middle,
        );
    }
    painter.rect_filled(
        rect.translate(vec2(0.0, 2.0)).expand(1.0),
        CornerRadius::same(radius.saturating_add(1)),
        Color32::from_black_alpha(shadow_alpha),
    );
    painter.rect_filled(rect, corner, fill);
    painter.rect_stroke(
        rect,
        corner,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );

    // Chevron: a thick three-point polyline with round caps and rounded tip.
    // The tip is nudged in the pointing direction so the mark looks centred.
    let stroke_w = (rect.height() * 0.048)
        .clamp(2.0, 3.6)
        .min(rect.width() * 0.16);
    let half_h = (rect.height() * 0.16)
        .clamp(4.0, 12.0)
        .min(rect.height() * 0.30);
    let half_w = half_h * 0.56;
    let c = rect.center();
    let dir = if right { 1.0 } else { -1.0 };
    let base_x = c.x + dir * (-half_w + stroke_w * 0.3);
    let tip_x = c.x + dir * (half_w + stroke_w * 0.3);
    let top = pos2(base_x, c.y - half_h);
    let tip = pos2(tip_x, c.y);
    let bottom = pos2(base_x, c.y + half_h);
    painter.add(egui::Shape::line(
        vec![top, tip, bottom],
        Stroke::new(stroke_w, glyph),
    ));
    let cap = stroke_w * 0.5;
    painter.circle_filled(top, cap, glyph);
    painter.circle_filled(tip, cap, glyph);
    painter.circle_filled(bottom, cap, glyph);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ThemeColors, ThemePreset};
    use eframe::egui::{Context, Event, FullOutput, Key, Modifiers, PointerButton, RawInput};

    fn bounds() -> Rect {
        Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))
    }

    fn view_bounds() -> Rect {
        Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))
    }

    fn press(pos: Pos2) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::default(),
        }
    }

    fn release(pos: Pos2) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::default(),
        }
    }

    fn enter() -> Event {
        Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    fn close(a: f32, b: f32, tol: f32) -> bool {
        (a - b).abs() <= tol
    }

    /// Headless egui driver with a synthetic clock and a fixed screen rect.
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

        fn run_raw(&mut self, events: Vec<Event>, add: impl FnOnce(&Context)) -> FullOutput {
            self.time += 1.0 / 60.0;
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0))),
                time: Some(self.time),
                predicted_dt: 1.0 / 60.0,
                events,
                ..Default::default()
            };
            let mut add = Some(add);
            self.ctx.run(raw, |ctx| {
                if let Some(add) = add.take() {
                    add(ctx);
                }
            })
        }

        /// One frame with the content inside a real `TopBottomPanel::top`.
        fn panel<R>(
            &mut self,
            events: Vec<Event>,
            add: impl FnOnce(&mut Ui) -> R,
        ) -> (R, FullOutput) {
            let mut add = Some(add);
            let mut result = None;
            let full = self.run_raw(events, |ctx| {
                egui::TopBottomPanel::top("controls-test").show(ctx, |ui| {
                    if let Some(add) = add.take() {
                        result = Some(add(ui));
                    }
                });
            });
            (result.expect("panel UI ran"), full)
        }
    }

    fn painted_text(output: &FullOutput) -> String {
        output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    // ----- pure geometry -------------------------------------------------

    #[test]
    fn track_is_a_thin_rail_near_the_right_edge() {
        let b = bounds();
        let track = Scrubber::track_rect(b);
        assert!(close(track.width(), 8.0, 1e-4));
        assert!(close(track.right(), b.right() - 12.0, 1e-4));
        assert!(close(track.top(), b.top() + 60.0, 1e-4));
        assert!(close(track.bottom(), b.bottom() - 60.0, 1e-4));
    }

    #[test]
    fn thumb_roundtrip_matches_track_positions() {
        let b = bounds();
        let s = Scrubber::new();
        let track = Scrubber::track_rect(b);
        let thumb_h = s.thumb_rect(b, 0.5).height();
        assert!(close(thumb_h, 34.0, 1e-4));
        let travel = track.height() - thumb_h;
        for t in [0.0_f32, 0.25, 0.5, 0.75, 1.0] {
            let thumb = s.thumb_rect(b, t);
            assert!(
                close(thumb.center().x, track.center().x, 1e-4),
                "thumb stays on the rail"
            );
            assert!(close(thumb.height(), thumb_h, 1e-4));
            assert!(close(thumb.top(), track.top() + t * travel, 1e-3));
            // Exact slot at the top and bottom of the rail.
            if t == 0.0 {
                assert!(close(thumb.top(), track.top(), 1e-4));
            }
            if t == 1.0 {
                assert!(close(thumb.bottom(), track.bottom(), 1e-4));
            }
            // Geometry inverse: the thumb centre maps back to `t`.
            let back = (thumb.center().y - track.top() - thumb_h * 0.5) / travel;
            assert!(close(back, t, 1e-4));
            assert_eq!(drag_to_progress(b, thumb_h, thumb.center().y, 0.0), Some(t));
            // Grabbing off-centre stores the offset and keeps the same progress.
            let grab_offset = 11.0;
            let press_y = thumb.center().y + grab_offset;
            let dragged = drag_to_progress(b, thumb_h, press_y, grab_offset).unwrap();
            assert!(close(dragged, t, 1e-4));
            // hits_thumb agrees with the painted rectangle.
            assert!(s.hits_thumb(b, t, thumb.center()));
            assert!(s.hits_thumb(b, t, thumb.left_top() + vec2(1.0, 1.0)));
        }
    }

    #[test]
    fn hits_thumb_is_false_on_empty_track() {
        let b = bounds();
        let s = Scrubber::new();
        let track = Scrubber::track_rect(b);
        // At progress 0.5 the thumb is around the middle of the rail.
        assert!(s.hits_thumb(b, 0.5, s.thumb_rect(b, 0.5).center()));
        // The rail centre is far from the thumb at progress 0.1, yet inside the track.
        let rail_point = track.center();
        assert!(track.contains(rail_point));
        assert!(!s.hits_thumb(b, 0.1, rail_point));
        // A point on the rail near the top is not on the thumb at mid progress.
        let upper_rail = pos2(track.center().x, track.top() + 4.0);
        assert!(track.contains(upper_rail));
        assert!(!s.hits_thumb(b, 0.5, upper_rail));
        // Nor is a point in the viewer away from the rail.
        assert!(!s.hits_thumb(b, 0.5, b.center()));
    }

    #[test]
    fn progress_is_clamped_and_nan_is_zero() {
        let b = bounds();
        let s = Scrubber::new();
        assert_eq!(s.thumb_rect(b, f32::NAN), s.thumb_rect(b, 0.0));
        assert_eq!(s.thumb_rect(b, -0.5), s.thumb_rect(b, 0.0));
        assert_eq!(s.thumb_rect(b, 1.5), s.thumb_rect(b, 1.0));
        assert_eq!(s.thumb_rect(b, f32::INFINITY), s.thumb_rect(b, 1.0));
        assert_eq!(s.thumb_rect(b, f32::NEG_INFINITY), s.thumb_rect(b, 0.0));
        assert!(close(
            s.thumb_rect(b, -0.5).top(),
            Scrubber::track_rect(b).top(),
            1e-4
        ));
        assert!(close(
            s.thumb_rect(b, 1.5).bottom(),
            Scrubber::track_rect(b).bottom(),
            1e-4
        ));

        let thumb_h = s.thumb_rect(b, 0.5).height();
        assert_eq!(drag_to_progress(b, thumb_h, -50_000.0, 0.0), Some(0.0));
        assert_eq!(drag_to_progress(b, thumb_h, 50_000.0, 0.0), Some(1.0));
        assert_eq!(drag_to_progress(b, thumb_h, f32::NAN, 0.0), Some(0.0));
        assert_eq!(
            drag_to_progress(b, thumb_h, 300.0, f32::INFINITY),
            Some(0.0)
        );

        let out = ScrubberOutput::default();
        assert!(!out.changed && !out.active && !out.hovered_thumb && out.value == 0.0);
    }

    #[test]
    fn compact_and_degenerate_bounds_stay_valid() {
        let s = Scrubber::new();
        // Short viewer: smaller thumb, still inside the rail.
        let short = Rect::from_min_size(pos2(10.0, 20.0), vec2(300.0, 50.0));
        let track = Scrubber::track_rect(short);
        for t in [0.0_f32, 0.5, 1.0] {
            let thumb = s.thumb_rect(short, t);
            assert!(thumb.height() < 34.0 && thumb.height() > 0.0);
            assert!(thumb.top() >= short.top() && thumb.bottom() <= short.bottom());
            assert!(thumb.left() >= short.left() && thumb.right() <= short.right());
            assert!(track.contains(thumb.center()));
        }
        // A track with no room to travel reports no drag instead of dividing by zero.
        let tiny = Rect::from_min_size(Pos2::ZERO, vec2(40.0, 5.0));
        let tiny_thumb = s.thumb_rect(tiny, 0.5);
        assert!(tiny_thumb.width() >= 0.0 && tiny_thumb.height() >= 0.0);
        assert_eq!(drag_to_progress(tiny, tiny_thumb.height(), 3.0, 0.0), None);
    }

    #[test]
    fn nav_buttons_stay_inside_symmetric_and_clear_of_scrubber() {
        let s = Scrubber::new();
        for size in [
            vec2(800.0, 600.0),
            vec2(560.0, 420.0),
            vec2(180.0, 240.0),
            vec2(100.0, 80.0),
            vec2(60.0, 40.0),
        ] {
            let b = Rect::from_min_size(pos2(17.0, 23.0), size);
            let (left, right) = nav_button_rects(b);
            assert!(b.contains_rect(left), "left button inside {size:?}");
            assert!(b.contains_rect(right), "right button inside {size:?}");
            assert!(
                close(left.width(), right.width(), 1e-4)
                    && close(left.height(), right.height(), 1e-4)
            );
            assert!(close(left.center().y, right.center().y, 1e-4));
            assert!(close(left.center().y, b.center().y, 1e-4));
            // Mirror symmetric about the vertical centre line.
            assert!(close(
                left.center().x - b.left(),
                b.right() - right.center().x,
                1e-3
            ));
            assert!(close(
                left.center().x + right.center().x,
                b.left() + b.right(),
                1e-3
            ));
            if size.x >= 2.0 * NAV_BUTTON_SIZE.x + NAV_MIN_GAP {
                assert!(
                    !left.intersects(right),
                    "buttons do not overlap at width {}",
                    size.x
                );
            } else if size.x >= 2.0 * NAV_BUTTON_SIZE.x {
                assert!(
                    left.right() <= right.left() + 1e-3,
                    "buttons at least touch without overlapping"
                );
            }
            // On regular viewers the right pill leaves the scrubber rail and thumb untouched.
            if size.x >= 142.0 {
                let track = Scrubber::track_rect(b);
                assert!(!right.intersects(track));
                for t in [0.0_f32, 0.25, 0.5, 0.75, 1.0] {
                    assert!(
                        !right.intersects(s.thumb_rect(b, t)),
                        "nav clears the scrubber thumb at {t}"
                    );
                }
            }
        }
        let b = bounds();
        let (left, right) = nav_button_rects(b);
        assert_eq!(left.size(), NAV_BUTTON_SIZE);
        assert_eq!(right.size(), NAV_BUTTON_SIZE);
        assert!(close(left.left() - b.left(), 30.0, 1e-4));
        assert!(close(b.right() - right.right(), 30.0, 1e-4));
    }

    // ----- scrubber interaction -------------------------------------------

    struct ScrubberHarness {
        t: TestCtx,
        scrubber: Scrubber,
        progress: f32,
        colors: ThemeColors,
    }

    impl ScrubberHarness {
        fn new(progress: f32) -> Self {
            Self {
                t: TestCtx::new(),
                scrubber: Scrubber::new(),
                progress,
                colors: ThemeColors::preset(ThemePreset::Night),
            }
        }

        fn step(&mut self, events: Vec<Event>) -> ScrubberOutput {
            let Self {
                t,
                scrubber,
                progress,
                colors,
            } = self;
            let mut out = ScrubberOutput::default();
            t.run_raw(events, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        out = scrubber.show(ui, view_bounds(), *progress, "Page 12 / 300", colors);
                    });
            });
            if out.changed {
                *progress = out.value;
            }
            out
        }
    }

    #[test]
    fn scrubber_track_press_and_drag_do_nothing() {
        let b = view_bounds();
        let track = Scrubber::track_rect(b);
        let empty = pos2(track.center().x, track.top() + 8.0);
        let far = pos2(track.center().x, track.bottom() - 8.0);
        assert!(track.contains(empty) && track.contains(far));
        let mut h = ScrubberHarness::new(0.5);
        assert!(!h.scrubber.hits_thumb(b, 0.5, empty));

        let out = h.step(vec![Event::PointerMoved(empty)]); // register the overlay
        assert!(!out.changed && !out.active && !out.hovered_thumb);
        assert_eq!(out.value, 0.5);

        let out = h.step(vec![Event::PointerMoved(empty), press(empty)]);
        assert!(
            !out.changed && !out.active,
            "press on the empty track must not grab the thumb"
        );
        assert!(close(out.value, 0.5, 1e-6));
        assert!(!h.scrubber.is_dragging());

        let out = h.step(vec![Event::PointerMoved(far)]);
        assert!(
            !out.changed && !out.active,
            "dragging along the empty track is ignored"
        );
        assert!(close(out.value, 0.5, 1e-6));
        assert_eq!(h.progress, 0.5);
        assert!(!h.scrubber.is_dragging());

        let out = h.step(vec![Event::PointerMoved(far), release(far)]);
        assert!(!out.changed && !out.active);
        assert_eq!(h.progress, 0.5);
        assert!(!h.scrubber.is_dragging());
    }

    #[test]
    fn scrubber_thumb_press_hold_drag_and_release() {
        let b = view_bounds();
        let mut h = ScrubberHarness::new(0.5);
        let start = h.scrubber.thumb_rect(b, 0.5).center();
        let target = pos2(start.x, h.scrubber.thumb_rect(b, 0.9).center().y);
        assert!(!h.scrubber.is_dragging());

        // First pass registers the overlay with egui (hit testing uses the previous pass).
        let out = h.step(vec![Event::PointerMoved(pos2(5.0, 5.0))]);
        assert!(!out.hovered_thumb && !out.active && !out.changed);
        assert!(close(out.value, 0.5, 1e-6));

        // Hover only.
        let out = h.step(vec![Event::PointerMoved(start)]);
        assert!(out.hovered_thumb && !out.active && !out.changed);
        assert!(close(out.value, 0.5, 1e-6));
        assert!(!h.scrubber.is_dragging());

        // Press and hold without moving: active immediately, no value jump.
        let out = h.step(vec![Event::PointerMoved(start), press(start)]);
        assert!(
            out.active,
            "holding the pressed thumb is active before any movement"
        );
        assert!(!out.changed);
        assert!(close(out.value, 0.5, 1e-5));
        assert!(h.scrubber.is_dragging());

        let out = h.step(vec![]);
        assert!(out.active && !out.changed);
        assert!(close(out.value, 0.5, 1e-5));
        assert!(h.scrubber.is_dragging());

        // Move while held: progress follows the pointer, anchored to the grab point.
        let out = h.step(vec![Event::PointerMoved(target)]);
        assert!(out.changed && out.active);
        assert!(
            close(out.value, 0.9, 1e-4),
            "value {} should be 0.9",
            out.value
        );
        assert!(close(h.progress, 0.9, 1e-4));
        assert!(h.scrubber.is_dragging());
        assert!(h.scrubber.hits_thumb(b, h.progress, target));

        // Holding still again reports no further change.
        let out = h.step(vec![]);
        assert!(out.active && !out.changed);
        assert!(close(out.value, 0.9, 1e-4));

        // Release ends the drag and the hold state.
        let out = h.step(vec![release(target)]);
        assert!(!out.active && !out.changed);
        assert!(!h.scrubber.is_dragging());
        assert!(close(h.progress, 0.9, 1e-4));

        // Moving afterwards does not scrub any more.
        let out = h.step(vec![Event::PointerMoved(start)]);
        assert!(!out.active && !out.changed);
        assert!(
            !out.hovered_thumb,
            "the old thumb position is not hovered after the move"
        );
        assert!(close(h.progress, 0.9, 1e-4));
        assert!(!h.scrubber.is_dragging());
    }

    #[test]
    fn scrubber_grab_offset_prevents_jump_and_drag_clamps_to_ends() {
        let b = view_bounds();
        let mut h = ScrubberHarness::new(0.5);
        let thumb = h.scrubber.thumb_rect(b, 0.5);
        let pressed = thumb.center() + vec2(2.0, 12.0); // low on the thumb
        assert!(thumb.contains(pressed));
        let track = Scrubber::track_rect(b);

        let out = h.step(vec![Event::PointerMoved(pos2(5.0, 5.0))]); // register the overlay
        assert!(!out.hovered_thumb && !out.active && !out.changed);
        let out = h.step(vec![Event::PointerMoved(pressed)]);
        assert!(out.hovered_thumb);
        let out = h.step(vec![Event::PointerMoved(pressed), press(pressed)]);
        assert!(out.active && !out.changed);
        assert!(
            close(out.value, 0.5, 1e-5),
            "grabbing off-centre must not jump"
        );

        // Dragging far above/below the viewer clamps to 0 and 1.
        let out = h.step(vec![Event::PointerMoved(pos2(
            pressed.x,
            track.top() - 10_000.0,
        ))]);
        assert!(out.changed && out.active);
        assert_eq!(out.value, 0.0);
        assert_eq!(h.progress, 0.0);
        let out = h.step(vec![Event::PointerMoved(pos2(
            pressed.x,
            track.bottom() + 10_000.0,
        ))]);
        assert!(out.changed && out.active);
        assert_eq!(out.value, 1.0);
        assert_eq!(h.progress, 1.0);

        // A moved parent (which quantised progress) must not cause change spam while held still.
        h.progress = 0.98;
        let out = h.step(vec![]);
        assert!(out.active && !out.changed);
        assert_eq!(out.value, 1.0);
        let out = h.step(vec![release(pos2(pressed.x, track.bottom() + 10_000.0))]);
        assert!(!out.active && !out.changed);
        assert!(!h.scrubber.is_dragging());
    }

    #[test]
    fn scrubber_nan_progress_output_is_clamped() {
        let mut h = ScrubberHarness::new(f32::NAN);
        let out = h.step(vec![]);
        assert_eq!(out.value, 0.0);
        assert!(!out.changed && !out.active);
        let mut h = ScrubberHarness::new(3.0);
        let out = h.step(vec![]);
        assert_eq!(out.value, 1.0);
    }

    #[test]
    fn scrubber_paints_for_every_preset_and_state() {
        for preset in ThemePreset::ALL {
            let colors = ThemeColors::preset(preset);
            let b = view_bounds();
            let mut t = TestCtx::new();
            let mut scrubber = Scrubber::new();
            let mut progress = 0.4_f32;
            let center = scrubber.thumb_rect(b, progress).center();
            let target = pos2(center.x, scrubber.thumb_rect(b, 0.7).center().y);
            let mut states = Vec::new();
            let frames = [
                vec![Event::PointerMoved(pos2(5.0, 5.0))],
                vec![Event::PointerMoved(center)],
                vec![press(center)],
                vec![Event::PointerMoved(target)],
                vec![release(target)],
            ];
            for events in frames {
                let mut out = ScrubberOutput::default();
                let full = t.run_raw(events, |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| {
                            out = scrubber.show(ui, b, progress, "Page 12 / 300", &colors);
                        });
                });
                assert!(full.shapes.len() > 3, "rail, bubble and thumb are painted");
                if out.changed {
                    progress = out.value;
                }
                states.push(out);
            }
            // register, hover, press+hold, drag (bubble + halo), release
            assert!(!states[0].hovered_thumb && !states[0].active);
            assert!(states[1].hovered_thumb && !states[1].active);
            assert!(states[2].active && !states[2].changed);
            assert!(states[3].active && states[3].changed);
            assert!(close(states[3].value, 0.7, 1e-4));
            assert!(!states[4].active && !states[4].changed);
        }
    }

    /// Drive the scrubber on top of a full-viewer click-and-drag surface, the
    /// way `app.rs` does: the viewer response is registered first, the
    /// overlay second. Returns `(scrubber output, viewer dragged, viewer clicked)`.
    fn viewer_frame(
        t: &mut TestCtx,
        scrubber: &mut Scrubber,
        progress: &mut f32,
        events: Vec<Event>,
    ) -> (ScrubberOutput, bool, bool) {
        let b = view_bounds();
        let colors = ThemeColors::preset(ThemePreset::Day);
        let mut out = ScrubberOutput::default();
        let mut dragged = false;
        let mut clicked = false;
        t.run_raw(events, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    let viewer = ui.interact(
                        b,
                        ui.make_persistent_id("page-viewer"),
                        Sense::click_and_drag(),
                    );
                    out = scrubber.show(ui, b, *progress, "Page 3 / 10", &colors);
                    if out.changed {
                        *progress = out.value;
                    }
                    dragged = viewer.dragged();
                    clicked = viewer.clicked();
                });
        });
        (out, dragged, clicked)
    }

    #[test]
    fn scrubber_thumb_wins_drag_over_the_viewer_and_empty_track_leaves_viewer_alone() {
        let b = view_bounds();
        let mut t = TestCtx::new();
        let mut scrubber = Scrubber::new();
        let mut progress = 0.5_f32;
        let start = scrubber.thumb_rect(b, progress).center();
        let target = pos2(start.x, scrubber.thumb_rect(b, 0.8).center().y);

        let (out, _, _) = viewer_frame(
            &mut t,
            &mut scrubber,
            &mut progress,
            vec![Event::PointerMoved(pos2(5.0, 5.0))],
        );
        assert!(!out.hovered_thumb && !out.active);
        let (out, _, _) = viewer_frame(
            &mut t,
            &mut scrubber,
            &mut progress,
            vec![Event::PointerMoved(start)],
        );
        assert!(out.hovered_thumb && !out.active);

        // Drag starting on the thumb: the scrubber owns it, the viewer does not pan.
        let (out, viewer_dragged, _) = viewer_frame(
            &mut t,
            &mut scrubber,
            &mut progress,
            vec![Event::PointerMoved(start), press(start)],
        );
        assert!(out.active && !out.changed && !viewer_dragged);
        let (out, viewer_dragged, _) = viewer_frame(
            &mut t,
            &mut scrubber,
            &mut progress,
            vec![Event::PointerMoved(target)],
        );
        assert!(
            out.active && out.changed && !viewer_dragged,
            "underlying viewer must not pan while scrubbing"
        );
        assert!(close(progress, 0.8, 1e-4) && close(out.value, 0.8, 1e-4));
        let (out, viewer_dragged, viewer_clicked) =
            viewer_frame(&mut t, &mut scrubber, &mut progress, vec![release(target)]);
        assert!(!out.active && !out.changed && !viewer_dragged && !viewer_clicked);
        assert!(close(progress, 0.8, 1e-4));

        // Drag starting on the empty rail: the overlay ignores it and the viewer pans.
        let track = Scrubber::track_rect(b);
        let rail = pos2(track.center().x, track.top() + 6.0);
        assert!(!scrubber.hits_thumb(b, progress, rail));
        let (out, _, _) = viewer_frame(
            &mut t,
            &mut scrubber,
            &mut progress,
            vec![Event::PointerMoved(rail)],
        );
        assert!(!out.active && !out.hovered_thumb);
        let (out, viewer_dragged, _) = viewer_frame(
            &mut t,
            &mut scrubber,
            &mut progress,
            vec![Event::PointerMoved(rail), press(rail)],
        );
        assert!(!out.active && !out.changed && !viewer_dragged);
        let end = rail - vec2(40.0, 20.0);
        let (out, viewer_dragged, _) = viewer_frame(
            &mut t,
            &mut scrubber,
            &mut progress,
            vec![Event::PointerMoved(end)],
        );
        assert!(!out.active && !out.changed, "rail drags never scrub");
        assert!(
            viewer_dragged,
            "the page viewer still receives drags outside the thumb"
        );
        assert!(close(progress, 0.8, 1e-4));
        let (out, viewer_dragged, viewer_clicked) =
            viewer_frame(&mut t, &mut scrubber, &mut progress, vec![release(end)]);
        assert!(!out.active && !out.changed && !viewer_dragged && !viewer_clicked);
        assert!(close(progress, 0.8, 1e-4));
    }

    // ----- zoom field interaction -----------------------------------------

    struct ZoomHarness {
        t: TestCtx,
        zoom: f32,
        origin: Pos2,
        text: String,
    }

    impl ZoomHarness {
        fn new(initial: f32) -> Self {
            Self {
                t: TestCtx::new(),
                zoom: initial,
                origin: Pos2::ZERO,
                text: String::new(),
            }
        }

        fn step(&mut self, events: Vec<Event>) -> bool {
            let Self {
                t,
                zoom,
                origin,
                text,
            } = self;
            let (changed, full) = t.panel(events, |ui| {
                *origin = ui.cursor().min;
                zoom_field(ui, zoom)
            });
            *text = painted_text(&full);
            changed
        }

        fn center(&self) -> Pos2 {
            self.origin + ZOOM_FIELD_SIZE * 0.5
        }

        /// Click the field and wait for egui to switch it into text-edit mode.
        fn open_editor(&mut self) {
            let center = self.center();
            let before = self.zoom;
            assert!(!self.step(vec![]), "first frame only lays out the field");
            self.text_on_first_frame();
            assert!(!self.step(vec![Event::PointerMoved(center)]));
            assert!(!self.step(vec![Event::PointerMoved(center), press(center)]));
            assert!(!self.step(vec![release(center)]));
            assert!(!self.step(vec![]));
            assert_eq!(
                self.zoom, before,
                "opening the editor must not change the zoom"
            );
        }

        fn text_on_first_frame(&self) {
            // The idle field shows the rounded factor with a percent suffix.
            let expected = format!("{:.0}%", (self.zoom * 100.0).round());
            assert!(
                self.text.contains(&expected),
                "expected {expected:?} in painted text {:?}",
                self.text
            );
        }

        /// Click, replace the selected text, then press Enter. Returns the
        /// change flag reported on the Enter frame.
        fn type_and_enter(&mut self, typed: &str) -> bool {
            self.open_editor();
            let before = self.zoom;
            let live = self.step(vec![Event::Text(typed.to_owned())]);
            assert!(!live, "typing {typed:?} must not commit before Enter");
            assert_eq!(
                self.zoom, before,
                "zoom must stay put while {typed:?} is being typed"
            );
            let committed = self.step(vec![enter()]);
            let settled = self.step(vec![]);
            assert!(
                !settled,
                "no change should be reported after the commit frame"
            );
            committed
        }
    }

    #[test]
    fn zoom_field_click_type_enter_commits_exact_percentage() {
        let mut h = ZoomHarness::new(1.25);
        assert!(!h.step(vec![]));
        h.text_on_first_frame();
        let center = h.center();
        assert!(!h.step(vec![Event::PointerMoved(center)]));
        assert!(!h.step(vec![Event::PointerMoved(center), press(center)]));
        assert!(!h.step(vec![release(center)]));
        assert!(!h.step(vec![])); // editing starts, "125" fully selected
        assert_eq!(h.zoom, 1.25);
        // The click selected everything, so typing replaces the whole value.
        // Keys arrive one at a time, like real typing; nothing is committed yet.
        for ch in ["1", "3", "7"] {
            assert!(!h.step(vec![Event::Text(ch.to_owned())]));
            assert_eq!(h.zoom, 1.25, "typing {ch} must not commit before Enter");
        }
        assert!(h.step(vec![enter()]));
        assert_eq!(h.zoom, 1.37);
        assert!(!h.step(vec![]));
        assert!(
            h.text.contains("137%"),
            "committed value is displayed: {:?}",
            h.text
        );
        assert!(!h.text.contains("125%"));
    }

    #[test]
    fn zoom_field_drag_updates_live_and_clamps() {
        let mut h = ZoomHarness::new(1.25);
        assert!(!h.step(vec![]));
        let c = h.center();
        assert!(!h.step(vec![Event::PointerMoved(c)]));
        assert!(!h.step(vec![Event::PointerMoved(c), press(c)]));
        // +20 pt right at 0.5% per point → +10%.
        assert!(h.step(vec![Event::PointerMoved(c + vec2(20.0, 0.0))]));
        assert!(
            close(h.zoom, 1.35, 1e-4),
            "zoom after first drag frame: {}",
            h.zoom
        );
        // Right and up both count: from (+20, 0) to (+30, -10) is another +10%.
        assert!(h.step(vec![Event::PointerMoved(c + vec2(30.0, -10.0))]));
        assert!(
            close(h.zoom, 1.45, 1e-4),
            "zoom after second drag frame: {}",
            h.zoom
        );
        // Holding still neither changes nor re-reports.
        assert!(!h.step(vec![]));
        assert!(close(h.zoom, 1.45, 1e-4));
        // Release ends the drag and the committed percentage stays.
        assert!(!h.step(vec![release(c + vec2(30.0, -10.0))]));
        assert!(!h.step(vec![]));
        assert!(close(h.zoom, 1.45, 1e-4));
        assert!(
            h.text.contains("145%"),
            "dragged value is displayed: {:?}",
            h.text
        );

        // Dragging far past either end clamps to 1% / 51200%.
        let mut h = ZoomHarness::new(1.25);
        assert!(!h.step(vec![]));
        let c = h.center();
        assert!(!h.step(vec![Event::PointerMoved(c)]));
        assert!(!h.step(vec![Event::PointerMoved(c), press(c)]));
        assert!(h.step(vec![Event::PointerMoved(c - vec2(1000.0, 0.0))]));
        assert_eq!(h.zoom, 0.01);
        assert!(h.step(vec![Event::PointerMoved(c + vec2(100_000.0, -100_000.0))]));
        assert_eq!(h.zoom, 512.0);
        assert!(!h.step(vec![release(c + vec2(100_000.0, -100_000.0))]));
        assert_eq!(h.zoom, 512.0);
        assert!(!h.step(vec![]));
        assert!(
            h.text.contains("51200%"),
            "clamped drag value is displayed: {:?}",
            h.text
        );
    }

    #[test]
    fn controls_fit_their_compact_layout_slots() {
        let mut t = TestCtx::new();
        let mut zoom = 1.0_f32;
        let mut zoom_size = Vec2::ZERO;
        t.panel(vec![], |ui| {
            let inner = ui.allocate_ui_with_layout(
                ZOOM_FIELD_SIZE,
                egui::Layout::centered_and_justified(egui::Direction::TopDown),
                |ui| {
                    zoom_field(ui, &mut zoom);
                    ui.min_rect().size()
                },
            );
            zoom_size = inner.inner;
        });
        assert!(
            close(zoom_size.x, 72.0, 1.0),
            "zoom field width {}",
            zoom_size.x
        );
        assert!(
            close(zoom_size.y, 24.0, 1.0),
            "zoom field height {}",
            zoom_size.y
        );

        let mut pages = 3usize;
        let mut pages_size = Vec2::ZERO;
        t.panel(vec![], |ui| {
            let inner = ui.allocate_ui_with_layout(
                vec2(300.0, 24.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    pages_dial(ui, &mut pages);
                    ui.min_rect().size()
                },
            );
            pages_size = inner.inner;
        });
        assert!(
            pages_size.x >= 110.0 && pages_size.x <= 137.0,
            "pages dial width {}",
            pages_size.x
        );
        assert!(
            close(pages_size.y, 24.0, 1.0),
            "pages dial height {}",
            pages_size.y
        );
    }

    #[test]
    fn zoom_field_typed_values_are_clamped_and_invalid_text_keeps_old() {
        // (typed text, expected factor, expected change flag); all start at 1.25.
        let cases: &[(&str, f32, bool)] = &[
            ("137", 1.37, true),
            (" 137 ", 1.37, true),
            ("137%", 1.37, true),
            ("137.6", 1.38, true),
            ("1e3", 10.0, true),
            ("125", 1.25, false),
            ("0", 0.01, true),
            ("-25", 0.01, true),
            ("0.4", 0.01, true),
            ("51201", 512.0, true),
            ("999999", 512.0, true),
            ("51200", 512.0, true),
            ("", 1.25, false),
            ("   ", 1.25, false),
            ("NaN", 1.25, false),
            ("-NaN", 1.25, false),
            ("abc", 1.25, false),
            ("12x", 1.25, false),
            ("1.2.3", 1.25, false),
        ];
        for &(typed, expected, changed) in cases {
            let mut h = ZoomHarness::new(1.25);
            assert!(!h.step(vec![]));
            let got = h.type_and_enter(typed);
            assert_eq!(got, changed, "change flag for {typed:?}");
            assert!(
                close(h.zoom, expected, 1e-6),
                "zoom for {typed:?}: got {}, expected {expected}",
                h.zoom
            );
            let shown = format!("{:.0}%", (expected * 100.0).round());
            assert!(
                h.text.contains(&shown),
                "display for {typed:?}: expected {shown:?} in {:?}",
                h.text
            );
        }
    }

    #[test]
    fn zoom_field_escape_cancels_typed_text() {
        let mut h = ZoomHarness::new(1.25);
        assert!(!h.step(vec![]));
        h.open_editor();
        assert!(!h.step(vec![Event::Text("300".to_owned())]));
        let esc = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        assert!(!h.step(vec![esc]));
        assert_eq!(h.zoom, 1.25);
        assert!(!h.step(vec![]));
        assert_eq!(h.zoom, 1.25);
        assert!(h.text.contains("125%"));
    }

    #[test]
    fn zoom_field_sanitises_input_and_never_quantises_wheel_zoom() {
        // Non-finite and out-of-range factors are clamped/sanitised and reported once.
        for (input, expected) in [
            (0.0_f32, 0.01_f32),
            (0.005, 0.01),
            (-3.0, 0.01),
            (1000.0, 512.0),
            (f32::INFINITY, 1.0),
            (f32::NAN, 1.0),
        ] {
            let mut h = ZoomHarness::new(input);
            assert!(h.step(vec![]), "sanitising {input} is a change");
            assert_eq!(h.zoom, expected, "sanitised {input}");
            assert!(!h.step(vec![]), "second frame of {input} is stable");
            assert_eq!(h.zoom, expected);
        }
        // A wheel-zoomed factor is shown rounded but kept at full precision.
        let mut h = ZoomHarness::new(1.374);
        assert!(!h.step(vec![]));
        assert_eq!(h.zoom, 1.374);
        assert!(
            h.text.contains("137%"),
            "rounded label expected in {:?}",
            h.text
        );
        assert!(!h.step(vec![]));
        assert_eq!(h.zoom, 1.374);
        // Drag commits the integer percentage shown.
        let c = h.center();
        assert!(!h.step(vec![Event::PointerMoved(c)]));
        assert!(!h.step(vec![Event::PointerMoved(c), press(c)]));
        assert!(!h.step(vec![release(c)]));
        assert_eq!(
            h.zoom, 1.374,
            "a plain click must not overwrite the wheel zoom"
        );
    }

    // ----- pages dial interaction ------------------------------------------

    struct PagesHarness {
        t: TestCtx,
        pages: usize,
        origin: Pos2,
        text: String,
    }

    impl PagesHarness {
        fn new(initial: usize) -> Self {
            Self {
                t: TestCtx::new(),
                pages: initial,
                origin: Pos2::ZERO,
                text: String::new(),
            }
        }

        fn step(&mut self, events: Vec<Event>) -> bool {
            let Self {
                t,
                pages,
                origin,
                text,
            } = self;
            let (changed, full) = t.panel(events, |ui| {
                *origin = ui.cursor().min;
                pages_dial(ui, pages)
            });
            *text = painted_text(&full);
            changed
        }

        // Deterministic child positions inside the 24 pt row.
        fn minus_center(&self) -> Pos2 {
            self.origin + vec2(12.0, 12.0)
        }
        fn value_center(&self) -> Pos2 {
            self.origin + vec2(28.0 + 17.0, 12.0)
        }
        fn plus_center(&self) -> Pos2 {
            self.origin + vec2(28.0 + 34.0 + 4.0 + 12.0, 12.0)
        }

        fn click(&mut self, pos: Pos2) -> bool {
            assert!(!self.step(vec![Event::PointerMoved(pos)]));
            assert!(!self.step(vec![Event::PointerMoved(pos), press(pos)]));
            let changed = self.step(vec![release(pos)]);
            assert!(!self.step(vec![]));
            changed
        }

        fn type_value(&mut self, typed: &str) -> bool {
            let c = self.value_center();
            assert!(!self.step(vec![Event::PointerMoved(c)]));
            assert!(!self.step(vec![Event::PointerMoved(c), press(c)]));
            assert!(!self.step(vec![release(c)]));
            assert!(!self.step(vec![]));
            let a = self.step(vec![Event::Text(typed.to_owned())]);
            let b = self.step(vec![enter()]);
            let c = self.step(vec![]);
            assert!(!c);
            a || b
        }
    }

    #[test]
    fn pages_dial_buttons_step_and_stop_at_bounds() {
        let mut h = PagesHarness::new(3);
        assert!(!h.step(vec![]));
        assert!(
            h.text.contains("pages") && h.text.contains('3'),
            "caption and value painted: {:?}",
            h.text
        );

        let plus = h.plus_center();
        assert!(h.click(plus), "3 -> 4");
        assert_eq!(h.pages, 4);
        assert!(h.click(plus));
        assert_eq!(h.pages, 5);
        // Go up to 8 and verify the disabled `+` does nothing further.
        for expected in 6..=8 {
            assert!(h.click(plus), "stepping up to {expected}");
            assert_eq!(h.pages, expected);
        }
        assert!(!h.click(plus), "+ at the maximum must not report a change");
        assert_eq!(h.pages, 8);

        let minus = h.minus_center();
        for expected in (1..=7).rev() {
            assert!(h.click(minus), "stepping down to {expected}");
            assert_eq!(h.pages, expected);
        }
        assert!(!h.click(minus), "- at the minimum must not report a change");
        assert_eq!(h.pages, 1);
    }

    #[test]
    fn pages_dial_typed_values_clamp_and_invalid_text_keeps_old() {
        let cases: &[(&str, usize, bool)] = &[
            ("5", 5, true),
            (" 6 ", 6, true),
            ("1", 1, true),
            ("0", 1, true),
            ("-4", 1, true),
            ("99", 8, true),
            ("8", 8, true),
            ("3", 3, false),
            ("", 3, false),
            ("   ", 3, false),
            ("NaN", 3, false),
            ("abc", 3, false),
            ("4.6", 5, true),
        ];
        for &(typed, expected, changed) in cases {
            let mut h = PagesHarness::new(3);
            assert!(!h.step(vec![]));
            let got = h.type_value(typed);
            assert_eq!(got, changed, "change flag for {typed:?}");
            assert_eq!(h.pages, expected, "pages for {typed:?}");
            let expected_text = format!("{}", expected);
            assert!(
                h.text.contains(&expected_text),
                "value {expected_text} painted for {typed:?}: {:?}",
                h.text
            );
            assert!(h.text.contains("pages"));
        }
        // Out-of-range input states are clamped and reported as changes.
        let mut h = PagesHarness::new(0);
        assert!(h.step(vec![]));
        assert_eq!(h.pages, 1);
        assert!(!h.step(vec![]));
        assert_eq!(h.pages, 1);
        let mut h = PagesHarness::new(42);
        assert!(h.step(vec![]));
        assert_eq!(h.pages, 8);
        assert!(!h.step(vec![]));
        assert_eq!(h.pages, 8);
    }

    // ----- navigation button painting smoke test ---------------------------

    #[test]
    fn nav_buttons_paint_without_panicking_in_every_state() {
        for preset in ThemePreset::ALL {
            let colors = ThemeColors::preset(preset);
            let mut t = TestCtx::new();
            let total_shapes = std::cell::Cell::new(0usize);
            let _ = t.run_raw(vec![], |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        let b = ui.max_rect();
                        let (left, right) = nav_button_rects(b);
                        let painter = ui.painter();
                        for hovered in [false, true] {
                            for enabled in [false, true] {
                                paint_nav_button(painter, left, false, hovered, enabled, &colors);
                                paint_nav_button(painter, right, true, hovered, enabled, &colors);
                                total_shapes.set(total_shapes.get() + 2);
                            }
                        }
                        // Degenerate rectangles are ignored rather than panicking.
                        paint_nav_button(painter, Rect::NOTHING, true, true, true, &colors);
                        paint_nav_button(
                            painter,
                            Rect::from_min_size(b.min, vec2(3.0, 2.0)),
                            true,
                            true,
                            true,
                            &colors,
                        );
                    });
            });
            assert_eq!(total_shapes.get(), 8);
        }
        // Actually render a frame containing nav buttons and confirm shapes were emitted.
        let colors = ThemeColors::preset(ThemePreset::Night);
        let mut t = TestCtx::new();
        let shapes = std::cell::Cell::new(0usize);
        let full = t.run_raw(vec![], |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    let (left, right) = nav_button_rects(ui.max_rect());
                    paint_nav_button(ui.painter(), left, false, false, true, &colors);
                    paint_nav_button(ui.painter(), right, true, true, true, &colors);
                    shapes.set(usize::from(true));
                });
        });
        assert_eq!(shapes.get(), 1);
        assert!(full.shapes.len() > 4, "painter produced shapes");
    }
}
