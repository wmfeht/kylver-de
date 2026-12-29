// SPDX-License-Identifier: MIT

use rune::{Cursor, Drag, El, Phase, Tx, col, el, row, spacer, text};

use super::{PanelStyle, is_positive_finite, resolve_pill_radius, scale_text_style};
use crate::look::KylverLook;
use crate::slider_snap::{SliderBounds, SliderSnapPoint};

const SLIDER_HIT_HEIGHT: f32 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelSliderEvent {
    pub value: f64,
    pub fraction: f32,
    pub phase: Phase,
}

impl PanelSliderEvent {
    fn from_target(target: f64, bounds: SliderBounds, span: f64, phase: Phase) -> Self {
        let clamped = target.clamp(bounds.min, bounds.max);
        let fraction = ((clamped - bounds.min) / span).clamp(0.0, 1.0) as f32;
        Self {
            value: clamped,
            fraction,
            phase,
        }
    }

    fn from_drag(drag: &Drag, bounds: SliderBounds, span: f64, snaps: &[SliderSnapPoint]) -> Self {
        let next = normalize_slider_position(drag.x, drag.w);
        let raw = bounds.min + f64::from(next) * span;
        let (value, fraction) = bounds.snap_value(raw, snaps).map_or((raw, next), |target| {
            (
                target,
                ((target - bounds.min) / span).clamp(0.0, 1.0) as f32,
            )
        });
        Self {
            value,
            fraction,
            phase: drag.phase,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PanelSliderSpec<'a> {
    pub key: &'a str,
    pub label: &'a str,
    pub a11y_label: &'a str,
    pub value_label: Option<&'a str>,
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub step: Option<f64>,
    pub ticks: &'a [(f64, Option<&'a str>)],
    pub snap_points: &'a [SliderSnapPoint],
    pub track_width: f32,
    pub muted: bool,
}

#[must_use]
pub fn normalize_slider_position(x: f32, width: f32) -> f32 {
    if !x.is_finite() || !is_positive_finite(width) {
        return 0.0;
    }
    (x / width).clamp(0.0, 1.0)
}

#[must_use]
pub fn panel_slider<S: 'static>(
    spec: PanelSliderSpec<'_>,
    look: &KylverLook,
    on_change: impl Fn(&mut S, f32, &mut Tx) + 'static,
) -> El {
    panel_slider_styled(spec, look, PanelStyle::from_look(look), on_change)
}

#[must_use]
pub fn panel_slider_styled<S: 'static>(
    spec: PanelSliderSpec<'_>,
    look: &KylverLook,
    style: PanelStyle,
    on_change: impl Fn(&mut S, f32, &mut Tx) + 'static,
) -> El {
    panel_slider_styled_with_events(spec, look, style, move |state, ev, tx| {
        on_change(state, ev.fraction, tx);
    })
}

fn slider_header(spec: PanelSliderSpec<'_>, look: &KylverLook, style: PanelStyle) -> Option<El> {
    let kit = &look.kit;
    let readout = spec.value_label.filter(|s| !s.is_empty());
    if spec.label.is_empty() && readout.is_none() {
        return None;
    }
    let mut header = row().w_full().items_center().mb(4.0);
    if !spec.label.is_empty() {
        header = header.child(
            text(spec.label)
                .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                .color(kit.c.text_base),
        );
    }
    if let Some(val_txt) = readout {
        header = header.child(spacer()).child(
            text(val_txt)
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(kit.c.text_muted),
        );
    }

    Some(header)
}

fn slider_track_width(requested: f32) -> f32 {
    if requested.is_finite() {
        requested.max(60.0)
    } else {
        160.0
    }
}

impl PanelSliderSpec<'_> {
    fn position(&self, value: f64) -> f32 {
        let fraction = (value - self.min) / (self.max - self.min);
        crate::clamp_unit(fraction as f32, 0.0) * self.track_width
    }

    fn accessible_track<S: 'static>(
        &self,
        on_event: impl Fn(&mut S, PanelSliderEvent, &mut Tx) + 'static,
    ) -> El {
        let bounds = SliderBounds::new(self.min, self.max);
        let value = self.value;
        let valid_span = bounds.span();
        let step = self
            .step
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or_else(|| valid_span.unwrap_or(0.0) / 100.0);
        let track = el()
            .key(format!("{}-track", self.key))
            .role("slider")
            .label(self.a11y_label)
            .a11y_value(
                self.value_label
                    .map_or_else(|| self.value.to_string(), str::to_owned),
            )
            .range_value(self.value, self.min, self.max);
        let Some(span) = valid_span.filter(|_| step > 0.0) else {
            return track.disabled(true);
        };
        let emit = std::rc::Rc::new(on_event);
        let snaps: Box<[SliderSnapPoint]> = self.snap_points.into();
        let commit = {
            let emit = emit.clone();
            move |state: &mut S, target: f64, tx: &mut Tx| {
                emit(
                    state,
                    PanelSliderEvent::from_target(target, bounds, span, Phase::Up),
                    tx,
                );
            }
        };
        let by_step = commit.clone();
        let limit = commit.clone();
        track
            .focusable(true)
            .range_step(step)
            .on_step(move |state: &mut S, steps: i32, tx: &mut Tx| {
                by_step(state, value + f64::from(steps) * step, tx);
            })
            .on_step_limit(move |state: &mut S, upper: bool, tx: &mut Tx| {
                limit(state, if upper { bounds.max } else { bounds.min }, tx);
            })
            .on_set_value(commit)
            .drag_threshold(0.0)
            .on_drag(move |state: &mut S, drag: &mut Drag, tx: &mut Tx| {
                emit(
                    state,
                    PanelSliderEvent::from_drag(drag, bounds, span, &snaps),
                    tx,
                );
            })
    }

    fn is_snap_tick(&self, value: f64) -> bool {
        self.snap_points
            .iter()
            .any(|s| s.value.is_finite() && (s.value - value).abs() <= 1e-6)
    }

    fn with_ticks(&self, mut track: El, look: &KylverLook, style: PanelStyle) -> El {
        let radius = resolve_pill_radius(1.0, style.corner_radius);
        // Below the thumb's travel, even at an exact tick value.
        for (index, &(value, _)) in self.ticks.iter().enumerate() {
            let x = (self.position(value) - 1.0).clamp(0.0, self.track_width - 2.0);
            let fill = if self.is_snap_tick(value) {
                look.kit.c.text_strong
            } else {
                look.kit.c.text_muted
            };
            track = track.child(
                el().key(format!("{}-tick-{index}", self.key))
                    .absolute(x, SLIDER_HIT_HEIGHT - 3.0)
                    .size(2.0, 3.0)
                    .radius(radius)
                    .fill(fill)
                    .a11y_hidden(),
            );
        }
        track
    }

    // Confine each caption between the midpoints to its neighbors. At the
    // ends, shift only the caption inward, keeping the mark at the actual value.
    fn caption_bounds(&self, index: usize, x: f32, desired: f32) -> (f32, f32) {
        let midpoint = |&(v, _): &(f64, Option<&str>)| (self.position(v) + x) * 0.5;
        let left = self.ticks[..index].last().map_or(0.0, midpoint);
        let right = self.ticks.get(index + 1).map_or(self.track_width, midpoint);
        let width = desired.min((right - left).max(0.0));
        ((x - width * 0.5).min(right - width).max(left), width)
    }

    fn tick_captions(&self, look: &KylverLook, style: PanelStyle) -> Option<El> {
        let font = scale_text_style(look.kit.ty.small, style.font_scale);
        let height = font.line_height.max(font.size * 1.3);
        let mut labels = None;
        for (index, &(value, label)) in self.ticks.iter().enumerate() {
            let Some(label) = label.filter(|s| !s.is_empty()) else {
                continue;
            };
            let desired = font.size * label.chars().count() as f32;
            let (x, width) = self.caption_bounds(index, self.position(value), desired);
            let caption = text(label)
                .key(format!("{}-tick-label-{index}", self.key))
                .font(font)
                .color(look.kit.c.text_muted)
                .max_w(width)
                .truncate()
                .a11y_hidden();
            let row = labels.unwrap_or_else(|| el().size(self.track_width, height));
            labels = Some(
                row.child(
                    el().absolute(x, 0.0)
                        .size(width, height)
                        .center()
                        .child(caption),
                ),
            );
        }
        labels
    }
}

#[must_use]
pub fn panel_slider_styled_with_events<S: 'static>(
    spec: PanelSliderSpec<'_>,
    look: &KylverLook,
    style: PanelStyle,
    on_event: impl Fn(&mut S, PanelSliderEvent, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let track_w = slider_track_width(spec.track_width);
    let spec = PanelSliderSpec {
        track_width: track_w,
        ..spec
    };
    let track_h = 6.0;
    let hit_h = SLIDER_HIT_HEIGHT;
    let knob_d = 12.0;
    let fill_w = spec.position(spec.value);
    let knob_x = (fill_w - knob_d * 0.5).clamp(0.0, (track_w - knob_d).max(0.0));
    let track_r = resolve_pill_radius(track_h * 0.5, style.corner_radius);
    let knob_r = resolve_pill_radius(knob_d * 0.5, style.corner_radius);

    let track_fill = kit.alpha(look.fill.muted, look.fill.muted.a * 0.72);
    let track_border = kit.alpha(kit.c.std_border, kit.c.std_border.a * 0.68);
    let (fill_color, knob_fill, knob_border) = if spec.muted {
        (kit.c.text_base, kit.c.text_strong, kit.c.text_strong)
    } else {
        (
            kit.c.bg_accent,
            look.transparency.opaque(kit.c.surface_raised),
            kit.c.border_active,
        )
    };
    let track = spec
        .accessible_track(on_event)
        .w(track_w)
        .h(hit_h)
        .focus_ring(2.0, 2.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .child(
            el().absolute(0.0, (hit_h - track_h) * 0.5)
                .size(track_w, track_h)
                .radius(track_r)
                .fill(track_fill)
                .border(1.0, track_border),
        )
        .child(
            el().absolute(0.0, (hit_h - track_h) * 0.5)
                .size(fill_w, track_h)
                .radius(track_r)
                .fill(fill_color),
        );

    let track = spec.with_ticks(track, look, style).child(
        el().key(format!("{}-thumb", spec.key))
            .absolute(knob_x, (hit_h - knob_d) * 0.5)
            .size(knob_d, knob_d)
            .radius(knob_r)
            .fill(knob_fill)
            .border(2.0, knob_border)
            .a11y_hidden(),
    );

    let mut slider = col().key(spec.key).w_full();
    if let Some(header) = slider_header(spec, look, style) {
        slider = slider.child(header);
    }
    slider = slider.child(track);
    if let Some(captions) = spec.tick_captions(look, style) {
        slider = slider.child(captions);
    }
    slider
}
