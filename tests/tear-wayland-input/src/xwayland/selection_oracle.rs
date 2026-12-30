// SPDX-License-Identifier: MIT

use kylver_compositor::xwayland::XWaylandSelectionBridge;
use smithay::wayland::selection::SelectionTarget;
use tear_host::Failure;

#[derive(Default, Clone, Debug)]
struct SlotModel {
    mimes: Option<Vec<String>>,
    advertised: bool,
}

impl SlotModel {
    fn pending_mimes(&self, x11_owns: bool) -> Option<Vec<String>> {
        if x11_owns || self.advertised {
            return None;
        }
        self.mimes.as_ref().filter(|list| !list.is_empty()).cloned()
    }
}

#[derive(Default, Clone, Debug)]
pub struct SelectionBridgeOracle {
    pub real: XWaylandSelectionBridge,
    clip: SlotModel,
    primary: SlotModel,
}

impl SelectionBridgeOracle {
    fn slot_mut(&mut self, target: SelectionTarget) -> &mut SlotModel {
        match target {
            SelectionTarget::Clipboard => &mut self.clip,
            SelectionTarget::Primary => &mut self.primary,
        }
    }

    pub fn record_wayland(
        &mut self,
        target: SelectionTarget,
        mimes: Option<Vec<String>>,
        advertised_while_focused: bool,
    ) -> Result<(), Failure> {
        self.real
            .record_wayland_selection(target, mimes.clone(), advertised_while_focused);
        let slot = self.slot_mut(target);
        match mimes {
            Some(list) if !list.is_empty() => {
                slot.mimes = Some(list);
                slot.advertised = advertised_while_focused;
            }
            _ => {
                slot.mimes = None;
                slot.advertised = false;
            }
        }
        self.verify()
    }

    pub fn record_x11(&mut self, target: SelectionTarget) -> Result<(), Failure> {
        self.real.record_x11_selection(target);
        *self.slot_mut(target) = SlotModel::default();
        self.verify()
    }

    pub fn clear(&mut self, target: SelectionTarget) -> Result<(), Failure> {
        self.real.clear_selection(target);
        *self.slot_mut(target) = SlotModel::default();
        self.verify()
    }

    pub fn clear_all(&mut self) -> Result<(), Failure> {
        self.real.clear_all();
        self.clip = SlotModel::default();
        self.primary = SlotModel::default();
        self.verify()
    }

    pub fn disconnect_xwayland(&mut self) -> Result<(), Failure> {
        self.real.on_xwayland_disconnected();
        self.clip.advertised = false;
        self.primary.advertised = false;
        self.verify()
    }

    pub fn mark_advertised(&mut self, target: SelectionTarget) -> Result<(), Failure> {
        self.real.mark_advertised_while_xwayland_focused(target);
        let slot = self.slot_mut(target);
        if slot.mimes.is_some() {
            slot.advertised = true;
        }
        self.verify()
    }

    fn check_pending(&self, x11_owns_clip: bool, x11_owns_primary: bool) -> Result<(), Failure> {
        let actual = self
            .real
            .pending_readvertisements(x11_owns_clip, x11_owns_primary);
        let mut expected = Vec::new();
        if let Some(m) = self.clip.pending_mimes(x11_owns_clip) {
            expected.push((SelectionTarget::Clipboard, m));
        }
        if let Some(m) = self.primary.pending_mimes(x11_owns_primary) {
            expected.push((SelectionTarget::Primary, m));
        }
        if actual != expected {
            return Err(Failure::assert(
                "xwayland-selection-readvertise-oracle",
                format!(
                    "pending_readvertisements({x11_owns_clip}, {x11_owns_primary})={actual:?}, expected {expected:?}"
                ),
            ));
        }
        Ok(())
    }

    fn verify(&self) -> Result<(), Failure> {
        for (target, slot) in [
            (SelectionTarget::Clipboard, &self.clip),
            (SelectionTarget::Primary, &self.primary),
        ] {
            let mimes_match = self.real.tracked_mimes(target) == slot.mimes.as_deref();
            let adv_match =
                self.real.is_advertised_while_xwayland_focused(target) == slot.advertised;
            if !mimes_match || !adv_match {
                return Err(Failure::assert(
                    "xwayland-selection-bridge-state",
                    format!("selection bridge diverged on {target:?}"),
                ));
            }
        }
        for (clip, primary) in [(false, false), (true, false), (false, true), (true, true)] {
            self.check_pending(clip, primary)?;
        }
        Ok(())
    }
}
