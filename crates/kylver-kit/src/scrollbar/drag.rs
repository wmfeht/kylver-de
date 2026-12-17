// SPDX-License-Identifier: MIT

//! Thumb grabs, track jumps, and instant scrolling during a drag.

use std::time::Duration;

use rune::{Drag, Phase, Tx};

use super::{Inner, finite_non_neg, offset_at, thumb};

impl Inner {
    pub(super) fn drag(&self, d: &Drag, tx: &mut Tx) {
        let Some(look) = self.look() else {
            return;
        };
        let p = self.pos.get();
        let a = look.along();
        let (_, track, shows) = self.track();
        if d.phase == Phase::Up {
            self.end_drag(tx);
            return;
        }
        if !shows {
            return;
        }
        let along = if look.horizontal { d.x } else { d.y } - finite_non_neg(look.ends);
        let (start, len) = thumb(p.offset[a], p.max[a], p.viewport[a], track, look.min_length);
        if d.phase == Phase::Down && self.begin_drag(along, start, len) {
            return;
        }
        let to = offset_at(
            along - self.grab.get(),
            p.max[a],
            p.viewport[a],
            track,
            look.min_length,
        );
        if negligible_move(p.offset[a], to, p.max[a]) {
            return;
        }
        let target = self.target.borrow().clone();
        let mut offset = p.offset;
        offset[a] = to;
        tx.scroll_to_instant(target, offset[0], offset[1]);
    }

    /// Return true for a thumb grab. A track press instead jumps to center the thumb.
    fn begin_drag(&self, along: f32, start: f32, len: f32) -> bool {
        let was_held = self.held();
        self.dragging.set(true);
        self.finish_hold_change(was_held);
        let on_thumb = (start..=start + len).contains(&along);
        self.grab
            .set(if on_thumb { along - start } else { len / 2.0 });
        on_thumb
    }

    fn end_drag(&self, tx: &mut Tx) {
        let was_held = self.held();
        let was_dragging = self.dragging.replace(false);
        self.finish_hold_change(was_held);
        if was_dragging {
            tx.wake_after(Duration::ZERO);
        }
    }
}

fn negligible_move(from: f32, to: f32, max: f32) -> bool {
    let at_end = to == 0.0 || to == max;
    // Always reach the endpoints, even for subpixel moves.
    to == from || (!at_end && (to - from).abs() < 0.5)
}

#[cfg(test)]
mod tests {
    use super::negligible_move;

    #[test]
    fn subpixel_drag_reaches_both_ends_without_repeating_scrolls() {
        assert!(negligible_move(12.0, 12.25, 100.0));
        assert!(!negligible_move(12.0, 12.5, 100.0));
        assert!(!negligible_move(0.25, 0.0, 100.0));
        assert!(!negligible_move(99.75, 100.0, 100.0));
        assert!(negligible_move(100.0, 100.0, 100.0));
    }
}
