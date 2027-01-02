// SPDX-License-Identifier: MIT

use super::{ScrollAction, ScrollApp};
use kylver_kit::panel_ui::normalize_slider_position;
use kylver_kit::{KylverLook, scrollbar_offset_at, scrollbar_thumb, to_rune_color};
use kylver_tokens::{Rgba, SemanticTokens, kylver_light};

fn in_bounds(value: f32, range: std::ops::RangeInclusive<f32>) -> bool {
    value.is_finite() && range.contains(&value)
}

fn positive(x: f32) -> bool {
    x.is_finite() && x > 0.0
}

fn positive_or_zero(x: f32) -> f32 {
    if positive(x) { x } else { 0.0 }
}

fn nonnegative(x: f32) -> bool {
    x.is_finite() && x >= 0.0
}

#[derive(Clone, Copy)]
struct Thumb {
    start: f32,
    len: f32,
}

struct ThumbCase {
    offset: f32,
    max: f32,
    shown: f32,
    track: f32,
    min_len: f32,
}

impl ThumbCase {
    fn thumb_at(&self, offset: f32) -> Thumb {
        let (start, len) = scrollbar_thumb(offset, self.max, self.shown, self.track, self.min_len);
        Thumb { start, len }
    }

    fn offset_at(&self, thumb: Thumb) -> f32 {
        scrollbar_offset_at(thumb.start, self.max, self.shown, self.track, self.min_len)
    }

    fn can_roundtrip(&self, thumb: Thumb) -> bool {
        positive(self.track)
            && positive(self.max)
            && positive(self.shown)
            && nonnegative(self.offset)
            && self.offset <= self.max
            && (self.track - thumb.len) > 1e-3
    }
}

impl ScrollApp {
    pub(super) fn check_case(&mut self, action: ScrollAction) {
        match action {
            ScrollAction::CheckThumbMath {
                offset,
                max,
                shown,
                track,
                min_len,
            } => self.check_thumb(ThumbCase {
                offset,
                max,
                shown,
                track,
                min_len,
            }),
            ScrollAction::CheckLookSanitization {
                light,
                focused,
                roundness,
                base_size,
                surface_opacity,
                frosted,
                blur,
                hover_width,
            } => {
                let mut tokens = if light {
                    kylver_light()
                } else {
                    SemanticTokens::dark_default()
                };
                tokens.roundness = roundness;
                tokens.typography.base_size = base_size;
                tokens.transparency.surface_opacity = surface_opacity;
                tokens.transparency.frosted_glass = frosted;
                tokens.transparency.backdrop_blur = blur;

                let look = KylverLook::from_tokens_with_focus(&tokens, focused)
                    .with_scrollbar_hover_width(hover_width);
                self.check_look(
                    look,
                    Rgba {
                        r: roundness,
                        g: surface_opacity,
                        b: blur,
                        a: base_size,
                    },
                );
            }
            _ => unreachable!("only invariant probes are dispatched here"),
        }
    }

    fn check_thumb(&mut self, case: ThumbCase) {
        let thumb = case.thumb_at(case.offset);
        self.check_geometry(&case, thumb);
        let off = case.offset_at(thumb);
        self.check_offset(&case, thumb, off);
        if positive(case.max) && positive(case.track) {
            self.check_monotonicity(&case);
        }
    }

    fn check_geometry(&mut self, case: &ThumbCase, thumb: Thumb) {
        let Thumb { start, len } = thumb;
        let ThumbCase {
            offset,
            max,
            shown,
            track,
            min_len,
        } = *case;
        let invalid = !start.is_finite() || !len.is_finite() || start < 0.0 || len < 0.0;
        if invalid {
            self.invariant_err = Some((
                "thumb-finite-nonneg".to_owned(),
                format!("thumb({offset},{max},{shown},{track},{min_len}) = ({start},{len})"),
            ));
        } else if nonnegative(track) {
            self.check_track(thumb, track);
        }
    }

    fn check_track(&mut self, thumb: Thumb, track: f32) {
        let Thumb { start, len } = thumb;
        if len > track + 1e-4 {
            self.invariant_err = Some((
                "thumb-len-le-track".to_owned(),
                format!("thumb len {len} > track {track}"),
            ));
        }
        if start + len > track + 1e-3 {
            self.invariant_err = Some((
                "thumb-fits-in-track".to_owned(),
                format!("thumb start({start}) + len({len}) > track({track})"),
            ));
        }
    }

    fn check_offset(&mut self, case: &ThumbCase, thumb: Thumb, off: f32) {
        let Thumb { start, len } = thumb;
        let ThumbCase {
            offset,
            max,
            shown,
            track,
            min_len,
        } = *case;
        let safe_max = positive_or_zero(max);
        if !nonnegative(off) || off > safe_max + 1e-3 {
            self.invariant_err = Some((
                "offset-at-clamped".to_owned(),
                format!("offset_at({start}) = {off} outside [0, {safe_max}]"),
            ));
        }
        // Round-trip when travel > 0 and offset in [0, max].
        if case.can_roundtrip(thumb) {
            let err = (off - offset).abs();
            if err > (max * 1e-3).max(0.05) {
                self.invariant_err = Some((
                    "thumb-offset-roundtrip".to_owned(),
                    format!(
                        "roundtrip failed: offset={offset}, thumb=({start},{len}), back={off} (max={max}, shown={shown}, track={track}, min={min_len})"
                    ),
                ));
            }
        }
    }

    fn check_monotonicity(&mut self, case: &ThumbCase) {
        let track = case.track;
        let s0 = case.thumb_at(0.0).start;
        let sm = case.thumb_at(case.max * 0.5).start;
        let Thumb { start: se, len: le } = case.thumb_at(case.max);
        if s0 > sm + 1e-4 || sm > se + 1e-4 {
            self.invariant_err = Some((
                "thumb-monotonic".to_owned(),
                format!("non-monotonic thumb starts: 0->{s0}, mid->{sm}, end->{se}"),
            ));
        }
        if (se + le - track).abs() > 1e-3 {
            self.invariant_err = Some((
                "thumb-end-reaches-track-end".to_owned(),
                format!("at max scroll se({se})+le({le}) != track({track})"),
            ));
        }
    }

    fn check_look(&mut self, look: KylverLook, color: Rgba) {
        let bleed = look.effects.max_bleed_px();
        let scale = look.font_scale();
        let r = look.round(8.0);
        let cr = look.concentric_round(8.0, 2.0);
        let slider_p = normalize_slider_position(50.0, 100.0);
        let _ = to_rune_color(color);
        if !in_bounds(bleed, 0.0..=64.0) {
            self.invariant_err = Some((
                "look-bleed-clamped".to_owned(),
                format!("max_bleed_px={bleed} invalid"),
            ));
        }
        if !in_bounds(scale, 0.5..=2.5) {
            self.invariant_err = Some((
                "look-font-scale-clamped".to_owned(),
                format!("font_scale={scale} invalid"),
            ));
        }
        self.check_rounding(r, cr);
        if !in_bounds(slider_p, 0.0..=1.0) {
            self.invariant_err = Some((
                "slider-pos-unit".to_owned(),
                format!("normalize_slider_position={slider_p} invalid"),
            ));
        }
    }

    fn check_rounding(&mut self, r: f32, cr: f32) {
        let invalid = !nonnegative(r) || !nonnegative(cr) || cr > r + 1e-4;
        if invalid {
            self.invariant_err = Some((
                "look-concentric-round".to_owned(),
                format!("round={r}, concentric_round={cr} invalid"),
            ));
        }
    }

    pub(super) fn check_overflow(&mut self) {
        // Check live ScrollBar overflows() matches geometry expectation.
        let s = &self.rt.state;
        let p = s.bar.pos();
        let a = if s.look.horizontal { 0 } else { 1 };
        let vp = positive_or_zero(p.viewport[a]);
        let max = positive_or_zero(p.max[a]);
        let ends = positive_or_zero(s.look.ends);
        let start_gap = positive_or_zero(s.look.start);
        let trough = (vp - start_gap).max(0.0);
        let track = (trough - 2.0 * ends).max(0.0);
        let expected_shows = max > 0.5 && track > 0.0 && track >= s.look.min_length.max(0.0);
        if s.bar.overflows() != expected_shows {
            self.invariant_err = Some((
                "scrollbar-overflows-matches".to_owned(),
                format!(
                    "bar.overflows()={} != expected {expected_shows} (max={max}, track={track}, min={})",
                    s.bar.overflows(),
                    s.look.min_length
                ),
            ));
        }
    }
}
