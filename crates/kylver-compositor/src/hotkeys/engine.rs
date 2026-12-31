// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_protocol::ipc::{AppHotkeySource, AppHotkeySummary};

use super::trigger::{HotkeyDenyReason, HotkeyModifiers, HotkeyTrigger, check_safe_trigger};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HotkeyId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterHotkeyRequest {
    pub id: Option<HotkeyId>,
    pub source: AppHotkeySource,
    pub app_id: String,
    pub shortcut_id: String,
    pub description: String,
    pub trigger: HotkeyTrigger,
}

pub type RegisterHotkeyResult =
    Result<(HotkeyId, String, Vec<HotkeyAction>), (HotkeyDenyReason, String, Vec<HotkeyAction>)>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeyScope {
    pub locked: bool,
    pub keyboard_shortcuts_inhibited: bool,
    pub overview_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotkeyAction {
    Triggered {
        id: HotkeyId,
        source: AppHotkeySource,
        app_id: String,
        time_msec: u32,
        needs_activation_token: bool,
    },
    Released {
        id: HotkeyId,
        source: AppHotkeySource,
        time_msec: u32,
    },
    Revoked {
        id: HotkeyId,
        source: AppHotkeySource,
        reason: HotkeyDenyReason,
        message: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HotkeyInputOutcome {
    pub consume: bool,
    pub actions: Vec<HotkeyAction>,
}

#[derive(Clone, Debug)]
struct RegisteredHotkey {
    id: HotkeyId,
    source: AppHotkeySource,
    app_id: String,
    shortcut_id: String,
    description: String,
    trigger: HotkeyTrigger,
    canonical_trigger: String,
}

#[derive(Clone, Copy, Debug)]
struct PendingLoneMod {
    id: HotkeyId,
    tainted: bool,
}

#[derive(Debug)]
pub struct GlobalHotkeyEngine {
    next_id: u64,
    entries: HashMap<HotkeyId, RegisteredHotkey>,
    by_trigger: HashMap<HotkeyTrigger, HotkeyId>,
    pressed_keys: HashMap<u32, HotkeyId>,
    pressed_buttons: HashMap<u32, HotkeyId>,
    pending_lone_mods: HashMap<u32, PendingLoneMod>,
}

impl Default for GlobalHotkeyEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl GlobalHotkeyEngine {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: 1,
            entries: HashMap::new(),
            by_trigger: HashMap::new(),
            pressed_keys: HashMap::new(),
            pressed_buttons: HashMap::new(),
            pending_lone_mods: HashMap::new(),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn contains_trigger(&self, trigger: &HotkeyTrigger) -> bool {
        self.by_trigger.contains_key(trigger)
    }

    #[must_use]
    pub fn is_key_held(&self, keycode: u32) -> bool {
        self.pressed_keys.contains_key(&keycode)
    }

    #[must_use]
    pub fn is_button_held(&self, button: u32) -> bool {
        self.pressed_buttons.contains_key(&button)
    }

    pub fn register(
        &mut self,
        req: RegisterHotkeyRequest,
        time_msec: u32,
        compositor_conflicts: impl Fn(&HotkeyTrigger) -> bool,
    ) -> RegisterHotkeyResult {
        let mut release_actions = Vec::new();
        if let Some(existing_id) = req.id {
            release_actions.extend(self.remove_and_release(existing_id, time_msec));
        }

        if let Err((reason, msg)) = check_safe_trigger(req.trigger) {
            return Err((reason, msg.to_owned(), release_actions));
        }
        if compositor_conflicts(&req.trigger) {
            return Err((
                HotkeyDenyReason::AlreadyBound,
                "trigger conflicts with a compositor keybind".to_owned(),
                release_actions,
            ));
        }
        if let Some(&other_id) = self.by_trigger.get(&req.trigger)
            && Some(other_id) != req.id
        {
            return Err((
                HotkeyDenyReason::AlreadyBound,
                "trigger is already bound by another application".to_owned(),
                release_actions,
            ));
        }

        let id = req.id.unwrap_or_else(|| {
            let assigned = HotkeyId(self.next_id);
            self.next_id = self.next_id.saturating_add(1);
            assigned
        });
        let canonical = req.trigger.format_canonical();
        self.by_trigger.insert(req.trigger, id);
        self.entries.insert(
            id,
            RegisteredHotkey {
                id,
                source: req.source,
                app_id: req.app_id,
                shortcut_id: req.shortcut_id,
                description: req.description,
                trigger: req.trigger,
                canonical_trigger: canonical.clone(),
            },
        );
        Ok((id, canonical, release_actions))
    }

    pub fn update_description(&mut self, id: HotkeyId, description: String) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.description = description;
        }
    }

    pub fn unregister(&mut self, id: HotkeyId) -> bool {
        let Some(entry) = self.entries.remove(&id) else {
            return false;
        };
        if self.by_trigger.get(&entry.trigger) == Some(&id) {
            self.by_trigger.remove(&entry.trigger);
        }
        self.pressed_keys.retain(|_, held| *held != id);
        self.pressed_buttons.retain(|_, held| *held != id);
        self.pending_lone_mods.retain(|_, pending| pending.id != id);
        true
    }

    pub fn revoke(
        &mut self,
        id: HotkeyId,
        reason: HotkeyDenyReason,
        message: String,
        time_msec: u32,
    ) -> Vec<HotkeyAction> {
        let Some(entry) = self.entries.remove(&id) else {
            return Vec::new();
        };
        if self.by_trigger.get(&entry.trigger) == Some(&id) {
            self.by_trigger.remove(&entry.trigger);
        }
        let mut actions = self.release_id_if_held(id, entry.source, time_msec);
        self.pending_lone_mods.retain(|_, pending| pending.id != id);
        actions.push(HotkeyAction::Revoked {
            id,
            source: entry.source,
            reason,
            message,
        });
        actions
    }

    pub fn reconcile_compositor_conflicts(
        &mut self,
        time_msec: u32,
        compositor_conflicts: impl Fn(&HotkeyTrigger) -> bool,
    ) -> Vec<HotkeyAction> {
        let mut conflicting: Vec<HotkeyId> = self
            .entries
            .values()
            .filter(|entry| compositor_conflicts(&entry.trigger))
            .map(|entry| entry.id)
            .collect();
        conflicting.sort_unstable_by_key(|id| id.0);
        let mut actions = Vec::new();
        for id in conflicting {
            actions.extend(self.revoke(
                id,
                HotkeyDenyReason::AlreadyBound,
                "trigger now conflicts with a compositor keybind".to_owned(),
                time_msec,
            ));
        }
        actions
    }

    pub fn taint_lone_modifiers(&mut self) {
        for pending in self.pending_lone_mods.values_mut() {
            pending.tainted = true;
        }
    }

    pub fn cancel_active_presses(&mut self, time_msec: u32) -> Vec<HotkeyAction> {
        let mut actions = Vec::new();
        let mut held_ids: Vec<HotkeyId> = self
            .pressed_keys
            .drain()
            .map(|(_, id)| id)
            .chain(self.pressed_buttons.drain().map(|(_, id)| id))
            .collect();
        held_ids.sort_unstable_by_key(|id| id.0);
        held_ids.dedup();
        for id in held_ids {
            if let Some(entry) = self.entries.get(&id) {
                actions.push(HotkeyAction::Released {
                    id,
                    source: entry.source,
                    time_msec,
                });
            }
        }
        self.pending_lone_mods.clear();
        actions
    }

    pub fn on_key_press(
        &mut self,
        keycode: u32,
        is_repeat: bool,
        candidate_syms: &[u32],
        modifiers: HotkeyModifiers,
        scope: HotkeyScope,
        time_msec: u32,
    ) -> HotkeyInputOutcome {
        if is_repeat {
            return HotkeyInputOutcome {
                consume: self.pressed_keys.contains_key(&keycode),
                actions: Vec::new(),
            };
        }
        if scope.locked || scope.overview_active || scope.keyboard_shortcuts_inhibited {
            self.taint_lone_modifiers();
            return HotkeyInputOutcome::default();
        }
        let Some(matched) = self.match_key_candidates(candidate_syms, modifiers) else {
            self.taint_lone_modifiers();
            return HotkeyInputOutcome::default();
        };
        if matched.trigger.is_lone_modifier_tap() {
            self.pending_lone_mods.insert(
                keycode,
                PendingLoneMod {
                    id: matched.id,
                    tainted: false,
                },
            );
            return HotkeyInputOutcome::default();
        }
        self.taint_lone_modifiers();
        self.pressed_keys.insert(keycode, matched.id);
        HotkeyInputOutcome {
            consume: true,
            actions: vec![HotkeyAction::Triggered {
                id: matched.id,
                source: matched.source,
                app_id: matched.app_id,
                time_msec,
                needs_activation_token: true,
            }],
        }
    }

    pub fn on_key_release(
        &mut self,
        keycode: u32,
        scope: HotkeyScope,
        time_msec: u32,
    ) -> HotkeyInputOutcome {
        let mut outcome = HotkeyInputOutcome::default();
        if let Some(id) = self.pressed_keys.remove(&keycode) {
            outcome.consume = true;
            if let Some(entry) = self.entries.get(&id) {
                outcome.actions.push(HotkeyAction::Released {
                    id,
                    source: entry.source,
                    time_msec,
                });
            }
        }
        if let Some(pending) = self.pending_lone_mods.remove(&keycode)
            && !pending.tainted
            && !scope.locked
            && !scope.overview_active
            && !scope.keyboard_shortcuts_inhibited
            && let Some(entry) = self.entries.get(&pending.id)
        {
            outcome.actions.push(HotkeyAction::Triggered {
                id: pending.id,
                source: entry.source,
                app_id: entry.app_id.clone(),
                time_msec,
                needs_activation_token: true,
            });
            outcome.actions.push(HotkeyAction::Released {
                id: pending.id,
                source: entry.source,
                time_msec,
            });
        }
        outcome
    }

    pub fn on_button_press(
        &mut self,
        button: u32,
        modifiers: HotkeyModifiers,
        locked: bool,
        time_msec: u32,
    ) -> HotkeyInputOutcome {
        self.taint_lone_modifiers();
        if locked {
            return HotkeyInputOutcome::default();
        }
        // Try exact modifiers first; if none, also check bare auxiliary button? No —
        // respect explicit modifier mask so CTRL+BTN_SIDE differs from BTN_SIDE.
        let trigger = HotkeyTrigger::canonical_button(modifiers, button);
        let Some(&id) = self.by_trigger.get(&trigger) else {
            return HotkeyInputOutcome::default();
        };
        let Some(entry) = self.entries.get(&id) else {
            return HotkeyInputOutcome::default();
        };
        self.pressed_buttons.insert(button, id);
        HotkeyInputOutcome {
            consume: true,
            actions: vec![HotkeyAction::Triggered {
                id,
                source: entry.source,
                app_id: entry.app_id.clone(),
                time_msec,
                needs_activation_token: true,
            }],
        }
    }

    pub fn on_button_release(&mut self, button: u32, time_msec: u32) -> HotkeyInputOutcome {
        let Some(id) = self.pressed_buttons.remove(&button) else {
            return HotkeyInputOutcome::default();
        };
        let mut actions = Vec::new();
        if let Some(entry) = self.entries.get(&id) {
            actions.push(HotkeyAction::Released {
                id,
                source: entry.source,
                time_msec,
            });
        }
        HotkeyInputOutcome {
            consume: true,
            actions,
        }
    }

    #[must_use]
    pub fn summaries(&self) -> Vec<AppHotkeySummary> {
        let mut out: Vec<AppHotkeySummary> = self
            .entries
            .values()
            .map(|entry| AppHotkeySummary {
                id: entry.id.0,
                source: entry.source,
                app_id: entry.app_id.clone(),
                shortcut_id: entry.shortcut_id.clone(),
                description: entry.description.clone(),
                trigger: entry.canonical_trigger.clone(),
                conflict: None,
            })
            .collect();
        out.sort_by(|a, b| {
            a.app_id
                .cmp(&b.app_id)
                .then_with(|| a.shortcut_id.cmp(&b.shortcut_id))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    fn match_key_candidates(
        &self,
        candidate_syms: &[u32],
        modifiers: HotkeyModifiers,
    ) -> Option<RegisteredHotkey> {
        for &sym in candidate_syms {
            let trigger = HotkeyTrigger::canonical_key(modifiers, sym);
            if let Some(&id) = self.by_trigger.get(&trigger)
                && let Some(entry) = self.entries.get(&id)
            {
                return Some(entry.clone());
            }
        }
        None
    }

    fn remove_and_release(&mut self, id: HotkeyId, time_msec: u32) -> Vec<HotkeyAction> {
        let Some(entry) = self.entries.remove(&id) else {
            return Vec::new();
        };
        if self.by_trigger.get(&entry.trigger) == Some(&id) {
            self.by_trigger.remove(&entry.trigger);
        }
        self.pending_lone_mods.retain(|_, pending| pending.id != id);
        self.release_id_if_held(id, entry.source, time_msec)
    }

    fn release_id_if_held(
        &mut self,
        id: HotkeyId,
        source: AppHotkeySource,
        time_msec: u32,
    ) -> Vec<HotkeyAction> {
        let mut was_held = false;
        self.pressed_keys.retain(|_, held| {
            if *held == id {
                was_held = true;
                false
            } else {
                true
            }
        });
        self.pressed_buttons.retain(|_, held| {
            if *held == id {
                was_held = true;
                false
            } else {
                true
            }
        });
        if was_held {
            vec![HotkeyAction::Released {
                id,
                source,
                time_msec,
            }]
        } else {
            Vec::new()
        }
    }
}
