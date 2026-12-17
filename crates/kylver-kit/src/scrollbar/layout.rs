// SPDX-License-Identifier: MIT

//! Track visibility, hit geometry, and live rectangle updates.

use rune::ScrollPos;

use super::{Inner, ScrollBarLook, finite_non_neg, thumb};

struct BarRects {
    band: [f32; 4],
    backdrop: [f32; 4],
    trough: [f32; 4],
    thumb: [f32; 4],
}

impl Inner {
    pub(super) fn track(&self) -> (f32, f32, bool) {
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

    pub(super) fn layout(&self) {
        let Some(look) = self.look() else {
            return;
        };
        let rects = self.rects(look);
        self.band.snap(rects.band);
        self.backdrop.snap(rects.backdrop);
        self.trough.snap(rects.trough);
        self.thumb.snap(rects.thumb);
    }

    pub(super) fn layout_resize(&self) {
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
}
