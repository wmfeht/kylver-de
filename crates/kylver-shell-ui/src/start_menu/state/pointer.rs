// SPDX-License-Identifier: MIT

use rune::PointerPress;

use super::StartMenuState;

// One logical pixel plus tolerance for wl_fixed_t and fractional-scale rounding.
const KEYBOARD_POINTER_DEAD_ZONE: f32 = 1.0 + 0.01;

impl StartMenuState {
    pub(super) fn reset_pointer_tracking(&mut self) {
        self.last_pointer_pos = None;
        self.keyboard_selection = false;
    }

    pub(super) fn guard_resting_pointer(&mut self) {
        self.keyboard_selection |= self.last_pointer_pos.is_some();
    }

    pub(super) fn guard_or_reset_pointer(&mut self) {
        if self.visible {
            self.guard_resting_pointer();
        } else {
            self.reset_pointer_tracking();
        }
    }

    pub(super) fn pointer_moved(&mut self, pos: PointerPress) -> bool {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            return false;
        }
        let next = (pos.x, pos.y);
        if self.keyboard_selection {
            let Some((x, y)) = self.last_pointer_pos else {
                self.last_pointer_pos = Some(next);
                return false;
            };
            if (pos.x - x).abs().max((pos.y - y).abs()) <= KEYBOARD_POINTER_DEAD_ZONE {
                return false;
            }
            self.last_pointer_pos = Some(next);
            self.keyboard_selection = false;
            return true;
        }
        if self.last_pointer_pos == Some(next) {
            return false;
        }
        self.last_pointer_pos = Some(next);
        true
    }
}
