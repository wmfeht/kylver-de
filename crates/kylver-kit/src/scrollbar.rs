// SPDX-License-Identifier: MIT

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use rune::{Color, Cursor, El, Live, ScrollPos, Spring, Tx, col};

use crate::look::KylverLook;

mod drag;
mod layout;

pub const HOLD: Duration = Duration::from_secs(1);

const FADE: Spring = Spring::new(0.18, 0.0);

const TINT: Spring = Spring::new(0.15, 0.0);

const DEFAULT_THICKNESS: f32 = 4.0;
const DEFAULT_MIN_LENGTH: f32 = 32.0;
const DEFAULT_BASE_RADIUS: f32 = 2.0;
const DEFAULT_TROUGH_OPACITY: f32 = 0.25;
const DEFAULT_TROUGH_HOVER_OPACITY: f32 = 0.45;

#[inline]
const fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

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

#[must_use]
pub fn offset_at(start: f32, max: f32, shown: f32, track: f32, min: f32) -> f32 {
    let max = finite_non_neg(max);
    let track = finite_non_neg(track);
    if !start.is_finite() {
        return 0.0;
    }
    if max <= 0.0 || track <= 0.0 {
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

#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct ScrollBarLook {
    pub horizontal: bool,
    pub thickness: f32,
    pub hover_thickness: Option<f32>,
    pub thumb_width: f32,
    pub min_length: f32,
    pub ends: f32,
    pub edge: f32,
    pub start: f32,
    pub margin: f32,
    pub thumb: Color,
    pub trough: Color,
    pub trough_hover: Color,
    pub base: Option<Color>,
    pub ring: Option<Color>,
    pub ring_width: f32,
    pub thumb_radius: f32,
    pub trough_radius: f32,
    pub animations: bool,
}

impl ScrollBarLook {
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

    #[must_use]
    pub const fn with_insets(mut self, edge: f32, ends: f32) -> Self {
        self.edge = edge;
        self.ends = ends;
        self
    }

    #[must_use]
    pub const fn horizontal(mut self) -> Self {
        self.horizontal = true;
        self
    }

    #[must_use]
    pub const fn with_animations(mut self, animations: bool) -> Self {
        self.animations = animations;
        self
    }

    const fn along(&self) -> usize {
        if self.horizontal { 0 } else { 1 }
    }

    fn track(&self, trough: f32) -> f32 {
        finite_non_neg(trough) - 2.0 * finite_non_neg(self.ends)
    }

    #[must_use]
    pub fn band(&self) -> f32 {
        self.thickness + 2.0 * self.margin
    }

    pub(crate) fn expanded_thickness(&self) -> f32 {
        self.hover_thickness
            .filter(|&w| w.is_finite() && w > self.thickness)
            .unwrap_or(self.thickness)
    }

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollBarMode {
    #[default]
    Overlay,
    Always,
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

#[derive(Clone)]
pub struct ScrollBar(Rc<Inner>);

impl Default for ScrollBar {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollBar {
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

    #[must_use]
    pub fn always() -> Self {
        let bar = Self::new();
        bar.set_mode(ScrollBarMode::Always);
        bar
    }

    pub fn set_mode(&self, mode: ScrollBarMode) {
        self.0.mode.set(mode);
        self.0.settle();
    }

    #[must_use]
    pub fn mode(&self) -> ScrollBarMode {
        self.0.mode.get()
    }

    pub fn follow(&self, p: ScrollPos) {
        self.0.follow(p);
    }

    pub fn follow_quiet(&self, p: ScrollPos) {
        self.0.follow_quiet(p);
    }

    pub fn follow_across(&self, p: ScrollPos) {
        self.0.outer.set(Some(p));
        self.0.layout();
    }

    pub fn release(&self) {
        self.0.release();
    }

    pub fn watch(&self) -> impl Fn(ScrollPos) + 'static {
        let bar = self.clone();
        move |p| bar.follow(p)
    }

    #[must_use]
    pub fn overflows(&self) -> bool {
        self.0.shows()
    }

    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.0.dragging.get()
    }

    #[must_use]
    pub fn pos(&self) -> ScrollPos {
        self.0.pos.get()
    }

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

#[must_use]
pub fn anchor(x: f32, y: f32, bar: El) -> El {
    col()
        .pin(Some(x), Some(y), None, None)
        .w(0.0)
        .h(0.0)
        .child(bar)
}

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

    fn shows(&self) -> bool {
        self.track().2
    }

    fn held(&self) -> bool {
        self.over.get() || self.dragging.get()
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
}

#[cfg(test)]
mod tests;
