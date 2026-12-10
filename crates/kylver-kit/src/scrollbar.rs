//! Thin hover-expanding scrollbars for Rune scroll viewports, styled from [`KylverLook`].
//!
//! Renders a sleek `4px` resting scrollbar that expands smoothly on pointer hover or thumb drag to
//! `look.scrollbar_hover_width` (default `8px`), supports thumb dragging, track jumping, and wheel
//! forwarding, and respects active theme colors, animations, and parametric corner roundness.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use rune::{Color, Cursor, Drag, El, Live, Phase, ScrollPos, Spring, Tx, col};

use crate::look::KylverLook;

/// How long an overlay scrollbar stays visible after scroll activity before fading out.
pub const HOLD: Duration = Duration::from_secs(1);

/// Fade in/out spring (`180ms` ease-out).
const FADE: Spring = Spring::new(0.18, 0.0);

/// Trough tint and hover-width expansion spring (`150ms`).
const TINT: Spring = Spring::new(0.15, 0.0);

/// Default resting scrollbar thickness in logical points.
const DEFAULT_THICKNESS: f32 = 4.0;
/// Default minimum thumb length in logical points.
const DEFAULT_MIN_LENGTH: f32 = 32.0;
/// Default base thumb/trough corner radius at `100%` roundness.
const DEFAULT_BASE_RADIUS: f32 = 2.0;
/// Default resting trough opacity multiplier.
const DEFAULT_TROUGH_OPACITY: f32 = 0.25;
/// Default hovered/dragged trough opacity multiplier.
const DEFAULT_TROUGH_HOVER_OPACITY: f32 = 0.45;

#[inline]
const fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

/// Computes the thumb's `(start, length)` along a track of length `track`.
#[must_use]
pub fn thumb(offset: f32, max: f32, shown: f32, track: f32, min: f32) -> (f32, f32) {
    let track = finite_non_neg(track);
    if track <= 0.0 {
        return (0.0, 0.0);
    }
    let max = finite_non_neg(max);
    let shown = finite_non_neg(shown);
    let min = finite_non_neg(min);
    let denom = shown + max;
    let raw_len = if denom.is_finite() && denom > 0.0 {
        track * shown / denom
    } else {
        0.0
    };
    let len = if raw_len.is_finite() {
        raw_len.max(min).min(track)
    } else {
        min.min(track)
    };
    let start = if max > 0.0 && offset.is_finite() {
        (track - len).max(0.0) * (offset / max).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (start, len)
}

/// Computes the scroll offset that places the thumb's start at `start` on the track, clamped to
/// `0.0..=max`.
#[must_use]
pub fn offset_at(start: f32, max: f32, shown: f32, track: f32, min: f32) -> f32 {
    let max = finite_non_neg(max);
    let track = finite_non_neg(track);
    if !start.is_finite() || max <= 0.0 || track <= 0.0 {
        return 0.0;
    }
    let (_, len) = thumb(0.0, max, shown, track, min);
    let travel = track - len;
    if !travel.is_finite() || travel <= 0.0 {
        return 0.0;
    }
    let offset = start / travel * max;
    if offset.is_finite() {
        offset.clamp(0.0, max)
    } else if offset.is_sign_positive() {
        max
    } else {
        0.0
    }
}

/// Visual tokens controlling a [`ScrollBar`]'s geometry, colors, and motion.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct ScrollBarLook {
    /// Along the viewport's bottom edge (horizontal); otherwise down its right edge (vertical).
    pub horizontal: bool,
    /// The trough's resting thickness in logical pixels.
    pub thickness: f32,
    /// Optional expanded trough thickness while hovered or dragged.
    pub hover_thickness: Option<f32>,
    /// The thumb's resting thickness, centered inside the trough.
    pub thumb_width: f32,
    /// Minimum thumb length along the scroll axis.
    pub min_length: f32,
    /// Gap between the thumb track and the trough's start/end edges.
    pub ends: f32,
    /// Gap between the scrollbar and the viewport edge it runs along (right or bottom).
    pub edge: f32,
    /// Gap between the trough start and the viewport's top (or left) edge.
    pub start: f32,
    /// Optional cross-axis margin band around the trough.
    pub margin: f32,
    /// Thumb fill color.
    pub thumb: Color,
    /// Trough fill color at rest.
    pub trough: Color,
    /// Trough fill color while hovered or dragged.
    pub trough_hover: Color,
    /// Optional opaque backdrop band behind the trough.
    pub base: Option<Color>,
    /// Optional inner ring around the trough.
    pub ring: Option<Color>,
    /// Width of [`Self::ring`] when set.
    pub ring_width: f32,
    /// Corner radius of the thumb (scaled by roundness; `0.0` when square).
    pub thumb_radius: f32,
    /// Corner radius of the trough (scaled by roundness; `0.0` when square).
    pub trough_radius: f32,
    /// Whether opacity, tint, and hover width animate via springs.
    pub animations: bool,
}

impl ScrollBarLook {
    /// Builds a [`ScrollBarLook`] from a [`KylverLook`], matching a `4px` resting scrollbar
    /// expanding to `look.scrollbar_hover_width` with accent thumb and `std_border` trough at
    /// `0.25` rest / `0.45` hover.
    #[must_use]
    pub fn from_look(look: &KylverLook) -> Self {
        let border = look.kit.c.std_border;
        let radius = look.round(DEFAULT_BASE_RADIUS);
        Self {
            horizontal: false,
            thickness: DEFAULT_THICKNESS,
            hover_thickness: look
                .scrollbar_hover_width
                .filter(|&w| w.is_finite() && w > 0.0),
            thumb_width: DEFAULT_THICKNESS,
            min_length: DEFAULT_MIN_LENGTH,
            ends: 0.0,
            edge: 0.0,
            start: 0.0,
            margin: 0.0,
            thumb: look.kit.c.bg_accent,
            trough: look.kit.alpha(border, border.a * DEFAULT_TROUGH_OPACITY),
            trough_hover: look
                .kit
                .alpha(border, border.a * DEFAULT_TROUGH_HOVER_OPACITY),
            base: None,
            ring: None,
            ring_width: 1.0,
            thumb_radius: radius,
            trough_radius: radius,
            animations: look.animations,
        }
    }

    /// Applies edge and end insets (e.g. `edge = 2.0, ends = 4.0` inside rounded cards).
    #[must_use]
    pub const fn with_insets(mut self, edge: f32, ends: f32) -> Self {
        self.edge = edge;
        self.ends = ends;
        self
    }

    /// Orients the scrollbar horizontally along the viewport's bottom edge.
    #[must_use]
    pub const fn horizontal(mut self) -> Self {
        self.horizontal = true;
        self
    }

    /// Enables or disables spring transitions (useful for deterministic headless tests or
    /// reduced-motion desktops).
    #[must_use]
    pub const fn with_animations(mut self, animations: bool) -> Self {
        self.animations = animations;
        self
    }

    /// Axis index along which the bar runs (`0` = horizontal, `1` = vertical).
    const fn along(&self) -> usize {
        if self.horizontal { 0 } else { 1 }
    }

    /// Usable thumb track length (`trough - 2 * ends`).
    fn track(&self, trough: f32) -> f32 {
        finite_non_neg(trough) - 2.0 * finite_non_neg(self.ends)
    }

    /// Cross-axis band thickness (`thickness + 2 * margin`).
    #[must_use]
    pub fn band(&self) -> f32 {
        self.thickness + 2.0 * self.margin
    }

    /// Expanded trough thickness when hover expansion is active and wider than rest.
    pub(crate) fn expanded_thickness(&self) -> f32 {
        self.hover_thickness
            .filter(|&w| w.is_finite() && w > self.thickness)
            .unwrap_or(self.thickness)
    }

    /// Effective `(thickness, thumb_width)` for resting vs. hovered/dragged state.
    pub(crate) fn active_widths(&self, held: bool) -> (f32, f32) {
        if !held {
            return (self.thickness, self.thumb_width);
        }
        let thickness = self.expanded_thickness();
        if thickness <= self.thickness {
            return (self.thickness, self.thumb_width);
        }
        let inset = (self.thickness - self.thumb_width).max(0.0);
        let thumb_width = (thickness - inset).max(self.thumb_width);
        (thickness, thumb_width)
    }

    const fn turned(&self, [across, along, thick, long]: [f32; 4]) -> [f32; 4] {
        if self.horizontal {
            [along, across, long, thick]
        } else {
            [across, along, thick, long]
        }
    }
}

/// Controls when a [`ScrollBar`] is visible when its viewport overflows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollBarMode {
    /// Fades in during scroll or hover and fades back out after [`HOLD`].
    #[default]
    Overlay,
    /// Shown whenever content overflows, hidden when content fits.
    Always,
}

struct BarRects {
    band: [f32; 4],
    backdrop: [f32; 4],
    trough: [f32; 4],
    thumb: [f32; 4],
}

struct Inner {
    look: Cell<Option<ScrollBarLook>>,
    mode: Cell<ScrollBarMode>,
    pos: Cell<ScrollPos>,
    outer: Cell<Option<ScrollPos>>,
    target: RefCell<String>,
    over: Cell<bool>,
    dragging: Cell<bool>,
    grab: Cell<f32>,
    band: Live<[f32; 4]>,
    backdrop: Live<[f32; 4]>,
    trough: Live<[f32; 4]>,
    thumb: Live<[f32; 4]>,
    fill: Live<Color>,
    opacity: Live<f32>,
}

/// Stateful handle driving a thin, hover-expanding Rune scrollbar overlay.
#[derive(Clone)]
pub struct ScrollBar(Rc<Inner>);

impl Default for ScrollBar {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollBar {
    /// Creates an overlay scrollbar ([`ScrollBarMode::Overlay`]) that hides until scrolled.
    #[must_use]
    pub fn new() -> Self {
        Self(Rc::new(Inner {
            look: Cell::new(None),
            mode: Cell::new(ScrollBarMode::Overlay),
            pos: Cell::new(ScrollPos::default()),
            outer: Cell::new(None),
            target: RefCell::new(String::new()),
            over: Cell::new(false),
            dragging: Cell::new(false),
            grab: Cell::new(0.0),
            band: Live::new([0.0; 4]),
            backdrop: Live::new([0.0; 4]),
            trough: Live::new([0.0; 4]),
            thumb: Live::new([0.0; 4]),
            fill: Live::new(Color::TRANSPARENT),
            opacity: Live::new(0.0),
        }))
    }

    /// Creates a scrollbar in [`ScrollBarMode::Always`] (shown whenever content overflows).
    #[must_use]
    pub fn always() -> Self {
        let bar = Self::new();
        bar.set_mode(ScrollBarMode::Always);
        bar
    }

    /// Sets when the scrollbar shows.
    pub fn set_mode(&self, mode: ScrollBarMode) {
        self.0.mode.set(mode);
        self.0.settle();
    }

    /// Returns the active [`ScrollBarMode`].
    #[must_use]
    pub fn mode(&self) -> ScrollBarMode {
        self.0.mode.get()
    }

    /// Updates scrollbar geometry from a viewport's [`ScrollPos`] callback.
    pub fn follow(&self, p: ScrollPos) {
        self.0.follow(p);
    }

    /// Tracks `p` without pulsing an overlay bar visible (for programmatic scrolls).
    pub fn follow_quiet(&self, p: ScrollPos) {
        self.0.follow_quiet(p);
    }

    /// Constrains cross-axis bar placement to an outer scroll viewport's visible slice.
    pub fn follow_across(&self, p: ScrollPos) {
        self.0.outer.set(Some(p));
        self.0.layout();
    }

    /// Resets hover and drag state (e.g. when a panel hides or resets).
    pub fn release(&self) {
        self.0.release();
    }

    /// Returns a handler suitable for `El::on_scroll_offset` that calls [`Self::follow`].
    pub fn watch(&self) -> impl Fn(ScrollPos) + 'static {
        let bar = self.clone();
        move |p| bar.follow(p)
    }

    /// Returns `true` when the viewport overflows and the scrollbar can display.
    #[must_use]
    pub fn overflows(&self) -> bool {
        self.0.shows()
    }

    /// Returns `true` while the user is actively dragging this scrollbar's thumb.
    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.0.dragging.get()
    }

    /// Returns the latest observed [`ScrollPos`].
    #[must_use]
    pub fn pos(&self) -> ScrollPos {
        self.0.pos.get()
    }

    /// Wraps `listing` so pointer movement over the scroll area reveals an overlay scrollbar.
    #[must_use]
    pub fn area(&self, listing: El) -> El {
        let bar = self.clone();
        col()
            .w_full()
            .h_full()
            .min_h(0.0)
            .min_w(0.0)
            .on_pointer_move_any(move |_, tx| {
                tx.live_only();
                bar.0.reveal();
            })
            .child(listing)
    }

    /// Builds the interactive scrollbar [`El`] bound to scroll viewport `target`.
    #[must_use]
    pub fn build<S: 'static>(&self, key: &str, target: &str, look: ScrollBarLook) -> El {
        let inner = &self.0;
        *inner.target.borrow_mut() = target.to_owned();
        inner.restyle(look);
        let fade = if look.animations { FADE } else { Spring::NONE };
        let tint = if look.animations { TINT } else { Spring::NONE };
        let bind_rect = |live: &Live<[f32; 4]>| {
            if look.animations && look.hover_thickness.is_some() {
                live.smooth(tint)
            } else {
                live.into()
            }
        };
        let thumb = col()
            .key("thumb")
            .absolute(0.0, 0.0)
            .live_rect(bind_rect(&inner.thumb))
            .radius(look.thumb_radius)
            .fill(look.thumb);
        let mut trough = col()
            .key("trough")
            .absolute(0.0, 0.0)
            .live_rect(bind_rect(&inner.trough))
            .radius(look.trough_radius)
            .live_fill(inner.fill.smooth(tint))
            .child(thumb);
        if let Some(ring) = look.ring {
            trough = trough.outline(look.ring_width, -look.ring_width, ring);
        }
        let mut band = col()
            .key(key.to_owned())
            .absolute(0.0, 0.0)
            .live_rect(&inner.band)
            .live_opacity(inner.opacity.smooth(fade).rest(fade))
            .cursor(Cursor::Default)
            .a11y_hidden()
            .keeps_text_selection()
            .on_middle_press(|_: &mut S, tx: &mut Tx| tx.live_only())
            .on_secondary_press(|_: &mut S, _, tx: &mut Tx| tx.live_only());
        if let Some(base) = look.base {
            band = band.child(
                col()
                    .key("backdrop")
                    .absolute(0.0, 0.0)
                    .live_rect(bind_rect(&inner.backdrop))
                    .fill(base),
            );
        }
        let (hover, drag) = (self.clone(), self.clone());
        band.on_hover_change_any(move |inside, tx| {
            tx.live_only();
            hover.0.hover(inside);
        })
        .on_drag_any(move |d, tx| {
            tx.live_only();
            drag.0.drag(d, tx);
        })
        .child(trough)
    }
}

impl std::fmt::Debug for ScrollBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScrollBar")
            .field("mode", &self.0.mode.get())
            .field("offset", &self.0.pos.get().offset)
            .finish()
    }
}

/// Pins a scrollbar [`El`] at `(x, y)` in a zero-sized anchor so it overlays without affecting
/// sibling flex layout.
#[must_use]
pub fn anchor(x: f32, y: f32, bar: El) -> El {
    col()
        .pin(Some(x), Some(y), None, None)
        .w(0.0)
        .h(0.0)
        .child(bar)
}

/// Wraps a full-size `viewport` together with one or more overlay scrollbar elements.
#[must_use]
pub fn overlay(viewport: El, bars: impl IntoIterator<Item = El>) -> El {
    let mut out = col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .clip_soft(0.0)
        .child(viewport);
    for bar in bars {
        out = out.child(anchor(0.0, 0.0, bar));
    }
    out
}

/// Wraps a scrollable `viewport` with a paired [`ScrollBar`] that forwards wheel events to
/// `scroll_key`.
#[must_use]
pub fn bounded_scroll_with_bar<S: 'static>(
    viewport: El,
    bar: &ScrollBar,
    bar_key: &str,
    scroll_key: &str,
    bar_look: ScrollBarLook,
) -> El {
    let bar_el = bar
        .build::<S>(bar_key, scroll_key, bar_look)
        .wheel_scrolls(scroll_key.to_owned());
    col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .child(viewport)
        .child(anchor(0.0, 0.0, bar_el))
}

impl Inner {
    fn look(&self) -> Option<ScrollBarLook> {
        self.look.get()
    }

    fn track(&self) -> (f32, f32, bool) {
        let Some(look) = self.look() else {
            return (0.0, 0.0, false);
        };
        let p = self.pos.get();
        let a = look.along();
        let vp = finite_non_neg(p.viewport[a]);
        let max = finite_non_neg(p.max[a]);
        let start = finite_non_neg(look.start);
        let min_len = finite_non_neg(look.min_length);
        let trough = (vp - start).max(0.0);
        let track = finite_non_neg(look.track(trough));
        (trough, track, max > 0.5 && track > 0.0 && track >= min_len)
    }

    fn shows(&self) -> bool {
        self.track().2
    }

    fn held(&self) -> bool {
        self.over.get() || self.dragging.get()
    }

    fn rects(&self, look: ScrollBarLook) -> BarRects {
        let p = self.pos.get();
        let a = look.along();
        let (trough, track, shows) = self.track();
        let (trough, track) = if shows { (trough, track) } else { (0.0, 0.0) };
        let hit_thickness = finite_non_neg(look.expanded_thickness());
        let margin = finite_non_neg(look.margin);
        let hit_band = hit_thickness + 2.0 * margin;
        let (vis_thickness, vis_thumb_width) = look.active_widths(self.held());
        let vis_thickness = finite_non_neg(vis_thickness);
        let vis_thumb_width = finite_non_neg(vis_thumb_width);
        let vis_band = vis_thickness + 2.0 * margin;
        let edge = finite_non_neg(look.edge);
        let start_gap = finite_non_neg(look.start);
        let ends = finite_non_neg(look.ends);
        let across = (self.width_across(a, p) - edge - hit_band).max(0.0);
        let vis_offset = (hit_band - vis_band).max(0.0);
        let (start, len) = if shows {
            thumb(p.offset[a], p.max[a], p.viewport[a], track, look.min_length)
        } else {
            (0.0, 0.0)
        };
        let inset = ((vis_thickness - vis_thumb_width) / 2.0).max(0.0);
        BarRects {
            band: look.turned([across, start_gap, hit_band, trough]),
            backdrop: look.turned([vis_offset, 0.0, vis_band, trough]),
            trough: look.turned([vis_offset + margin, 0.0, vis_thickness, trough]),
            thumb: look.turned([
                inset,
                if shows { ends + start } else { 0.0 },
                vis_thumb_width,
                len,
            ]),
        }
    }

    fn layout(&self) {
        let Some(look) = self.look() else {
            return;
        };
        let rects = self.rects(look);
        self.band.snap(rects.band);
        self.backdrop.snap(rects.backdrop);
        self.trough.snap(rects.trough);
        self.thumb.snap(rects.thumb);
    }

    fn layout_resize(&self) {
        let Some(look) = self.look() else {
            return;
        };
        if look.hover_thickness.is_none() {
            return;
        }
        let rects = self.rects(look);
        self.band.snap(rects.band);
        if look.animations {
            self.backdrop.set(rects.backdrop);
            self.trough.set(rects.trough);
            self.thumb.set(rects.thumb);
        } else {
            self.backdrop.snap(rects.backdrop);
            self.trough.snap(rects.trough);
            self.thumb.snap(rects.thumb);
        }
    }

    fn width_across(&self, a: usize, p: ScrollPos) -> f32 {
        let own = finite_non_neg(p.viewport[1 - a]);
        match self.outer.get() {
            Some(o) => {
                let outer_end = finite_non_neg(o.offset[1 - a]) + finite_non_neg(o.drawn[1 - a]);
                if outer_end.is_finite() {
                    outer_end.min(own)
                } else {
                    own
                }
            }
            None => own,
        }
    }

    fn restyle(&self, look: ScrollBarLook) {
        if self.look.replace(Some(look)) != Some(look) {
            self.fill.snap(if self.held() {
                look.trough_hover
            } else {
                look.trough
            });
            self.layout();
            self.settle();
        }
    }

    fn settle(&self) {
        if !self.shows() {
            self.opacity.snap(0.0);
        } else if self.mode.get() == ScrollBarMode::Always || self.held() {
            self.opacity.snap(1.0);
        }
    }

    fn follow(&self, mut p: ScrollPos) {
        p.viewport = p.drawn;
        let prev = self.pos.replace(p);
        self.layout();
        let a = self.look().map_or(1, |l| l.along());
        if !self.shows() || self.mode.get() == ScrollBarMode::Always {
            self.settle();
        } else if (prev.offset[a] - p.offset[a]).abs() >= 0.5 {
            self.reveal();
        }
    }

    fn follow_quiet(&self, mut p: ScrollPos) {
        p.viewport = p.drawn;
        self.pos.set(p);
        self.layout();
        self.settle();
    }

    fn reveal(&self) {
        if !self.shows() || self.mode.get() == ScrollBarMode::Always {
            return;
        }
        if self.held() {
            self.opacity.set(1.0);
        } else {
            self.opacity.pulse(1.0, 0.0, HOLD);
        }
    }

    fn finish_hold_change(&self, was_held: bool) {
        self.tint();
        if self.held() != was_held {
            self.layout_resize();
        }
        self.reveal();
    }

    fn hover(&self, inside: bool) {
        let was_held = self.held();
        self.over.set(inside);
        self.finish_hold_change(was_held);
    }

    fn release(&self) {
        self.over.set(false);
        self.dragging.set(false);
        if let Some(look) = self.look() {
            self.fill.snap(look.trough);
        }
        self.layout();
        if self.mode.get() == ScrollBarMode::Overlay {
            self.opacity.snap(0.0);
        }
        self.settle();
    }

    fn tint(&self) {
        let Some(look) = self.look() else {
            return;
        };
        self.fill.set(if self.held() {
            look.trough_hover
        } else {
            look.trough
        });
    }

    fn drag(&self, d: &mut Drag, tx: &mut Tx) {
        let Some(look) = self.look() else {
            return;
        };
        let p = self.pos.get();
        let a = look.along();
        let (_, track, shows) = self.track();
        if d.phase == Phase::Up {
            let was_held = self.held();
            let was_dragging = self.dragging.replace(false);
            self.finish_hold_change(was_held);
            if was_dragging {
                tx.wake_after(Duration::ZERO);
            }
            return;
        }
        if !shows {
            return;
        }
        let along = if look.horizontal { d.x } else { d.y } - finite_non_neg(look.ends);
        let (start, len) = thumb(p.offset[a], p.max[a], p.viewport[a], track, look.min_length);
        if d.phase == Phase::Down {
            let was_held = self.held();
            self.dragging.set(true);
            self.finish_hold_change(was_held);
            let on_thumb = (start..=start + len).contains(&along);
            self.grab
                .set(if on_thumb { along - start } else { len / 2.0 });
            if on_thumb {
                return;
            }
        }
        let to = offset_at(
            along - self.grab.get(),
            p.max[a],
            p.viewport[a],
            track,
            look.min_length,
        );
        let at_end = to == 0.0 || to == p.max[a];
        if to == p.offset[a] || (!at_end && (to - p.offset[a]).abs() < 0.5) {
            return;
        }
        let target = self.target.borrow().clone();
        if look.horizontal {
            tx.scroll_to_instant(target, to, p.offset[1]);
        } else {
            tx.scroll_to_instant(target, p.offset[0], to);
        }
    }
}

#[cfg(test)]
mod tests {
    use kylver_tokens::SemanticTokens;
    use rune::{Cx, Env, Runtime, ScrollPos, el};

    use super::*;

    fn scroll_pos(w: f32, offset: f32, max: f32, h: f32) -> ScrollPos {
        let mut p = ScrollPos::default();
        p.offset = [0.0, offset];
        p.max = [0.0, max];
        p.viewport = [w, h];
        p.drawn = [w, h];
        p
    }

    #[test]
    fn thumb_and_offset_math_round_trip_and_handle_edge_cases() {
        // 200px viewport, 600px max scroll (800px total), 200px track -> 50px thumb.
        let (start_0, len) = thumb(0.0, 600.0, 200.0, 200.0, 32.0);
        assert!((start_0 - 0.0).abs() < 1e-4);
        assert!((len - 50.0).abs() < 1e-4);

        let (start_mid, _) = thumb(300.0, 600.0, 200.0, 200.0, 32.0);
        assert!((start_mid - 75.0).abs() < 1e-4);

        let (start_end, _) = thumb(600.0, 600.0, 200.0, 200.0, 32.0);
        assert!((start_end - 150.0).abs() < 1e-4);

        let back_mid = offset_at(start_mid, 600.0, 200.0, 200.0, 32.0);
        assert!((back_mid - 300.0).abs() < 1e-3);

        // Minimum thumb length clamp
        let (_, min_len) = thumb(0.0, 10_000.0, 100.0, 200.0, 32.0);
        assert!((min_len - 32.0).abs() < 1e-4);

        // Non-finite / degenerate inputs stay safe
        assert_eq!(thumb(f32::NAN, 100.0, 100.0, 0.0, 32.0), (0.0, 0.0));
        assert_eq!(offset_at(f32::NAN, 100.0, 100.0, 200.0, 32.0), 0.0);
        assert_eq!(offset_at(-50.0, 100.0, 100.0, 200.0, 32.0), 0.0);
        assert_eq!(offset_at(500.0, 100.0, 100.0, 200.0, 32.0), 100.0);

        // Edge cases: max == 0.0 (content fits) and shown == 0.0
        let (fit_start, fit_len) = thumb(0.0, 0.0, 200.0, 200.0, 32.0);
        assert_eq!(fit_start, 0.0);
        assert!((fit_len - 200.0).abs() < 1e-4);
        assert_eq!(offset_at(50.0, 0.0, 200.0, 200.0, 32.0), 0.0);

        let (zero_shown_start, zero_shown_len) = thumb(50.0, 100.0, 0.0, 200.0, 32.0);
        assert!((zero_shown_len - 32.0).abs() < 1e-4);
        assert!((zero_shown_start - 84.0).abs() < 1e-4);

        // Sub-unit fractional `shown + max < 1.0` preserves exact ratio rather than distorting by denom.max(1.0)
        let (_, sub_unit_len) = thumb(0.0, 0.25, 0.25, 200.0, 10.0);
        assert!((sub_unit_len - 100.0).abs() < 1e-4);

        // Negative or non-finite `ends` never inflates or poisons `track()`.
        let mut bad_look = ScrollBarLook::from_look(&KylverLook::default());
        bad_look.ends = -10.0;
        assert_eq!(bad_look.track(100.0), 100.0);
        bad_look.ends = f32::NAN;
        assert_eq!(bad_look.track(100.0), 100.0);
    }

    #[test]
    fn scrollbar_look_derives_from_kylver_look_and_lays_out_in_rune() {
        let mut tokens = SemanticTokens::dark_default();
        tokens.roundness = 1.5;
        let look = KylverLook::from_tokens(&tokens);
        let bar_look = ScrollBarLook::from_look(&look)
            .with_insets(2.0, 4.0)
            .with_animations(false);
        assert_eq!(bar_look.thickness, 4.0);
        assert_eq!(bar_look.hover_thickness, Some(8.0));
        assert!((bar_look.thumb_radius - 3.0).abs() < 1e-4);
        assert_eq!(bar_look.active_widths(false), (4.0, 4.0));
        assert_eq!(bar_look.active_widths(true), (8.0, 8.0));

        struct Harness {
            bar: ScrollBar,
            look: ScrollBarLook,
        }

        fn view(s: &Harness, _cx: &mut Cx<Harness>) -> El {
            let mut list = col()
                .key("list-vp")
                .w(200.0)
                .h(120.0)
                .scroll(rune::ScrollSpec::default());
            for i in 0..20 {
                list = list.child(el().key(format!("row-{i}")).w_full().h(24.0));
            }
            let bar = s.bar.clone();
            let list = list.on_scroll_offset(move |p| bar.follow(p));
            bounded_scroll_with_bar::<Harness>(list, &s.bar, "list-bar", "list-vp", s.look)
        }

        let bar = ScrollBar::always();
        let mut rt = Runtime::new(
            Harness {
                bar: bar.clone(),
                look: bar_look,
            },
            view,
            (200.0, 120.0),
            Env::new(false, 1.0),
        );
        rt.frame(1.0 / 60.0);
        bar.follow(scroll_pos(200.0, 60.0, 360.0, 120.0));
        rt.frame(1.0 / 60.0);

        assert!(bar.overflows());
        assert!(
            rt.elements()
                .into_iter()
                .any(|e| e.key.as_deref() == Some("list-bar"))
        );
    }
}
