// SPDX-License-Identifier: MIT

use super::super::{
    DISABLED_OPACITY, card_surface, compact_font, control_border, icon_button, mix_srgb,
    panel_border,
};
use super::{EPSILON, KNOB, Range, SLIDER_WIDTH, SliderAction, SliderFieldState};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use rune::{Cursor, Drag, El, Phase, Tx, el, row, text};
use std::rc::Rc;

const PLAIN_KNOB: f32 = 14.0;
const PLAIN_TRACK_HEIGHT: f32 = 4.0;

#[derive(Clone, Copy)]
pub(in crate::controls) struct SliderStyle {
    pub track_width: f32,
    pub readout_width: f32,
    pub gap: f32,
    pub plain: bool,
    pub commit_on_release: bool,
    pub mark_frac: Option<f32>,
    pub backdrop: Option<rune::Color>,
}

#[derive(Clone, Copy)]
pub(in crate::controls) struct SliderInput {
    pub current: f64,
    pub style: SliderStyle,
}

impl SliderStyle {
    pub(in crate::controls) fn standard(look: &KylverLook, commit_on_release: bool) -> Self {
        Self {
            track_width: SLIDER_WIDTH,
            readout_width: 58.0,
            gap: look.space.md,
            plain: false,
            commit_on_release,
            mark_frac: None,
            backdrop: None,
        }
    }
}

fn readout(range: Range, current: f64, unit: &str) -> String {
    if unit.is_empty() {
        range.format(current)
    } else {
        format!("{}{}", range.format(current), unit)
    }
}

pub(in crate::controls) struct KeyedNumber<'a> {
    pub key: String,
    label: String,
    pub clamped: f64,
    range: Range,
    unit: &'a str,
}

impl<'a> KeyedNumber<'a> {
    pub(in crate::controls) fn new(
        field: super::super::FieldLabel,
        value: f64,
        range: Range,
        unit: &'a str,
    ) -> Self {
        let super::super::FieldLabel { key, label } = field;
        Self {
            key,
            label,
            clamped: range.clamp(value),
            range,
            unit,
        }
    }

    pub(in crate::controls) fn stepper(
        self,
        look: &KylverLook,
        disabled: bool,
        on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
    ) -> El {
        let Self {
            key,
            label,
            clamped,
            range,
            unit,
        } = self;
        let kit = &look.kit;
        let c = &kit.c;
        let can_dec = !disabled && clamped > range.min() + EPSILON;
        let can_inc = !disabled && clamped < range.max() - EPSILON;
        let on_change = Rc::new(on_change);
        let on_dec = Rc::clone(&on_change);
        let on_inc = Rc::clone(&on_change);

        let dec_val = range.stepped(clamped, -1);
        let inc_val = range.stepped(clamped, 1);

        let display = readout(range, clamped, unit);

        let dec_btn = icon_button(
            look,
            format!("{key}-dec"),
            format!("Decrease {label}"),
            IconName::Minus,
            !can_dec,
            move |s, tx| on_dec(s, dec_val, tx),
        );
        let inc_btn = icon_button(
            look,
            format!("{key}-inc"),
            format!("Increase {label}"),
            IconName::Plus,
            !can_inc,
            move |s, tx| on_inc(s, inc_val, tx),
        );

        let (readout_fill, readout_border, readout_ink) = if disabled {
            (c.surface_disabled, c.border_disabled, c.text_muted)
        } else {
            (look.fill.muted, control_border(look), c.text_base)
        };

        let control = row()
            .key(format!("{key}-stepper"))
            .disabled(disabled)
            .gap(6.0)
            .items_center()
            .child(dec_btn)
            .child(
                row()
                    .min_w(64.0)
                    .h(30.0)
                    .px(8.0)
                    .center()
                    .radius(look.round(8.0))
                    .fill(readout_fill)
                    .border(1.0, readout_border)
                    .child(text(display).font(compact_font(look)).color(readout_ink)),
            )
            .child(inc_btn);

        if disabled {
            control.layer_opacity(DISABLED_OPACITY)
        } else {
            control
        }
    }

    pub(in crate::controls) fn slider(
        self,
        look: &KylverLook,
        input: SliderInput,
        on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
    ) -> El {
        let SliderInput { current, style } = input;
        let Self {
            key,
            label,
            clamped,
            range,
            unit,
        } = self;
        let kit = &look.kit;
        let c = &kit.c;
        let frac = range.fraction(current) as f32;
        let track_w = style.track_width;
        let slider = el()
            .key(format!("{key}-slider"))
            .role("slider")
            .label(label)
            .a11y_value(readout(range, current, unit))
            .range_value(current, range.min(), range.max())
            .range_step(range.step())
            .size(track_w, 24.0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 2.0, c.border_focus);
        let slider = KeyedSlider {
            key,
            unit: unit.to_owned(),
            range,
            clamped,
        }
        .attach(slider, style.commit_on_release, on_change);
        let slider = if style.plain {
            plain_slider_track(slider, look, frac, style)
        } else {
            slider_track(slider, look, frac)
        };
        let readout_el = slider_readout_el(look, readout(range, current, unit), style);

        row()
            .gap(style.gap)
            .items_center()
            .child(slider)
            .child(readout_el)
    }
}

fn slider_readout_el(look: &KylverLook, readout_text: String, style: SliderStyle) -> El {
    let c = &look.kit.c;
    let label = text(readout_text)
        .font(compact_font(look))
        .color(c.text_base);
    if style.plain {
        row()
            .w(style.readout_width)
            .justify_end()
            .items_center()
            .child(label)
    } else {
        row()
            .min_w(style.readout_width)
            .h(30.0)
            .px(8.0)
            .center()
            .radius(look.round(8.0))
            .fill(look.fill.muted)
            .border(1.0, control_border(look))
            .child(label)
    }
}

struct KeyedSlider {
    key: String,
    unit: String,
    range: Range,
    clamped: f64,
}

impl KeyedSlider {
    fn entry<'a>(&self, s: &'a mut SettingsState) -> &'a mut SliderFieldState {
        s.slider_fields
            .entry(self.key.clone())
            .or_insert_with(|| SliderFieldState::new(self.clamped, self.range, self.unit.clone()))
    }

    fn update(&self, s: &mut SettingsState, action: SliderAction<'_>) -> Option<f64> {
        let entry = self.entry(s);
        if !entry.slider.dragging() {
            entry.sync(self.clamped);
        }
        if !entry.slider.apply(action) {
            return None;
        }
        let v = entry.slider.value();
        entry.set_from_slider(v);
        Some(v)
    }

    fn drag_commit(&self, s: &mut SettingsState, d: &Drag) -> Option<f64> {
        let entry = self.entry(s);
        if !entry.slider.dragging() {
            entry.sync(self.clamped);
        }
        let start_val = entry.slider.grab_start();
        let changed = entry.slider.apply(SliderAction::Drag(d, &[]));
        let v = entry.slider.value();
        if changed {
            entry.set_from_slider(v);
        }
        if d.phase == Phase::Up && !d.cancelled() {
            let start = start_val?;
            ((v - start).abs() > EPSILON).then_some(v)
        } else {
            None
        }
    }

    fn attach(
        self,
        slider: El,
        commit_on_release: bool,
        on_change: impl Fn(&mut SettingsState, f64, &mut Tx) + 'static,
    ) -> El {
        let layout = Rc::new(self);
        let drag = Rc::clone(&layout);
        let step = Rc::clone(&layout);
        let limit = Rc::clone(&layout);
        let on_change = Rc::new(on_change);
        let on_drag_cb = Rc::clone(&on_change);
        let on_step_cb = Rc::clone(&on_change);
        let on_limit_cb = Rc::clone(&on_change);
        slider
            .on_layout(move |s: &mut SettingsState, rect| {
                layout.entry(s).slider.set_width(rect[2]);
            })
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                let next = if commit_on_release {
                    drag.drag_commit(s, d)
                } else {
                    drag.update(s, SliderAction::Drag(d, &[]))
                };
                if let Some(v) = next {
                    on_drag_cb(s, v, tx);
                }
            })
            .on_step(move |s: &mut SettingsState, steps: i32, tx: &mut Tx| {
                if let Some(v) = step.update(s, SliderAction::Step(steps)) {
                    on_step_cb(s, v, tx);
                }
            })
            .on_step_limit(move |s: &mut SettingsState, max: bool, tx: &mut Tx| {
                if let Some(v) = limit.update(s, SliderAction::Limit(max)) {
                    on_limit_cb(s, v, tx);
                }
            })
    }
}

fn slider_track(slider: El, look: &KylverLook, frac: f32) -> El {
    let c = &look.kit.c;
    let knob = KNOB;
    let track_h = 4.0_f32;
    let track_w = SLIDER_WIDTH;
    let fill_w = (frac * (track_w - knob) + knob / 2.0).clamp(0.0, track_w);
    let knob_x = frac * (track_w - knob);

    slider
        .child(
            el().absolute(0.0, (24.0 - track_h) / 2.0)
                .size(track_w, track_h)
                .radius(track_h / 2.0)
                .fill(look.fill.muted)
                .border(1.0, panel_border(look))
                .a11y_hidden(),
        )
        .child(
            el().absolute(0.0, (24.0 - track_h) / 2.0)
                .size(fill_w, track_h)
                .radius(track_h / 2.0)
                .fill(c.bg_accent)
                .a11y_hidden(),
        )
        .child(
            el().absolute(knob_x, (24.0 - knob) / 2.0)
                .size(knob, knob)
                .radius(knob / 2.0)
                .fill(c.bg_accent)
                .border(1.5, c.bg_base)
                .a11y_hidden(),
        )
}

fn slider_unfilled_track_color(look: &KylverLook, backdrop: Option<rune::Color>) -> rune::Color {
    let base_bg = look.transparency.opaque(look.kit.c.bg_base);
    let card = super::super::composite_srgb_over(card_surface(look), base_bg);
    let surface = backdrop.map_or(card, |b| super::super::composite_srgb_over(b, card));
    let toward = if super::super::linear_luminance(surface) < 0.5 {
        rune::Color::WHITE
    } else {
        rune::Color::BLACK
    };
    let start = mix_srgb(surface, look.kit.c.text_muted, 0.45);
    for step in 0..=20 {
        let candidate = mix_srgb(start, toward, (step as f32) * 0.05);
        if super::super::linear_contrast_ratio(candidate, surface) >= 3.25 {
            return candidate;
        }
    }
    look.kit.c.text_muted
}

fn plain_slider_track(slider: El, look: &KylverLook, frac: f32, style: SliderStyle) -> El {
    let c = &look.kit.c;
    let track_w = style.track_width;
    let knob = PLAIN_KNOB;
    let track_h = PLAIN_TRACK_HEIGHT;
    let track_radius = look.round(999.0).min(track_h / 2.0);
    let knob_radius = look.round(999.0).min(knob / 2.0);
    let fill_w = (frac * (track_w - knob) + knob / 2.0).clamp(0.0, track_w);
    let knob_x = frac * (track_w - knob);
    let track_fill = slider_unfilled_track_color(look, style.backdrop);
    let mark_color = c.text_strong;

    let mut out = slider
        .child(
            el().key("track")
                .absolute(0.0, (24.0 - track_h) / 2.0)
                .size(track_w, track_h)
                .radius(track_radius)
                .fill(track_fill)
                .a11y_hidden(),
        )
        .child(
            el().key("fill")
                .absolute(0.0, (24.0 - track_h) / 2.0)
                .size(fill_w, track_h)
                .radius(track_radius)
                .fill(c.bg_accent)
                .a11y_hidden(),
        );
    if let Some(mf) = style.mark_frac {
        let mark_x = (mf * (track_w - knob) + knob / 2.0 - 1.0).clamp(0.0, track_w - 2.0);
        out = out.child(
            el().key("mark-nominal")
                .absolute(mark_x, 7.0)
                .size(2.0, 10.0)
                .radius(1.0)
                .fill(mark_color)
                .a11y_hidden(),
        );
    }
    out.child(
        el().key("thumb")
            .absolute(knob_x, (24.0 - knob) / 2.0)
            .size(knob, knob)
            .radius(knob_radius)
            .fill(c.text_strong)
            .a11y_hidden(),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::Arc;

    use rune::{Cx, Env, Key, KeyEvent, Runtime};

    use super::*;
    use crate::controls::keyed_slider_commit_control;
    use crate::host::InMemorySettingsHost;
    use crate::state::SettingsPage;

    thread_local! {
        static TEST_COMMITS: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
    }

    fn test_view(s: &SettingsState, _: &mut Cx<SettingsState>) -> El {
        keyed_slider_commit_control(
            s,
            &s.look,
            "test-commit".to_owned(),
            "Test Commit".to_owned(),
            50.0,
            Range::new(0.0, 100.0, 1.0),
            "%",
            |_state, val, _| {
                TEST_COMMITS.with(|c| c.borrow_mut().push(val));
            },
        )
    }

    fn make_runtime() -> Runtime<SettingsState> {
        TEST_COMMITS.with(|c| c.borrow_mut().clear());
        let host = Arc::new(InMemorySettingsHost::default());
        let state = SettingsState::new(host, SettingsPage::Appearance);
        let mut rt = Runtime::new(state, test_view, (320.0, 30.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn recorded_commits() -> Vec<f64> {
        TEST_COMMITS.with(|c| c.borrow().clone())
    }

    #[test]
    fn commit_slider_defers_callback_until_drag_release_and_commits_steps() {
        let mut rt = make_runtime();

        // Knob starts near x = 88 (50% of 176px track).
        rt.pointer_move(88.0, 15.0);
        rt.pointer_down(88.0, 15.0);
        rt.frame(0.0);
        rt.pointer_move(110.0, 15.0);
        rt.pointer_move(130.0, 15.0);
        rt.pointer_move(150.0, 15.0);
        rt.frame(0.0);
        assert!(
            recorded_commits().is_empty(),
            "drag moves must not fire commit callback"
        );
        let live_val = rt
            .state
            .slider_fields
            .get("test-commit")
            .expect("slider field state")
            .slider
            .value();
        assert!(live_val > 80.0, "expected live_val > 80.0, got {live_val}");

        rt.pointer_up(150.0, 15.0);
        rt.frame(0.0);
        let commits = recorded_commits();
        assert_eq!(commits.len(), 1);
        assert!((commits[0] - live_val).abs() < EPSILON);

        // Click on knob and release without moving -> no commit.
        rt.pointer_move(88.0, 15.0);
        rt.pointer_down(88.0, 15.0);
        rt.pointer_up(88.0, 15.0);
        rt.frame(0.0);
        assert_eq!(recorded_commits().len(), 1);

        // Track jump-click (down away from knob, then up) commits once on release.
        rt.pointer_move(168.0, 15.0);
        rt.pointer_down(168.0, 15.0);
        rt.frame(0.0);
        assert_eq!(recorded_commits().len(), 1);
        rt.pointer_up(168.0, 15.0);
        rt.frame(0.0);
        let commits = recorded_commits();
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[1], 100.0);

        // Keyboard step commits immediately while focused on the slider.
        rt.key(KeyEvent::from(Key::Right));
        rt.frame(0.0);
        let commits = recorded_commits();
        assert_eq!(commits.len(), 3);
        assert_eq!(commits[2], 51.0);
    }

    #[test]
    fn commit_slider_cancelled_drag_does_not_commit() {
        let mut rt = make_runtime();

        rt.pointer_move(88.0, 15.0);
        rt.pointer_down(88.0, 15.0);
        rt.frame(0.0);
        rt.pointer_move(140.0, 15.0);
        rt.frame(0.0);
        let dragged = rt
            .state
            .slider_fields
            .get("test-commit")
            .expect("slider field state")
            .slider
            .value();
        assert!(dragged > 70.0, "expected dragged > 70.0, got {dragged}");
        rt.key(KeyEvent::from(Key::Escape));
        rt.pointer_up(140.0, 15.0);
        rt.frame(0.0);
        assert!(recorded_commits().is_empty());
    }
}
