// SPDX-License-Identifier: MIT

//! Overview keyboard command/filter mapping and workflow chord dispatch on [`KylverState`].

use kylver_core::{
    Action, CloseOverviewMode, KeyChord, KeyModifiers, OverviewDirection, OverviewItemId,
    OverviewState, OverviewTargetAction,
};
use kylver_luau::{WorkflowContext, builtin_keybind_by_id, format_key_chord};
use smithay::input::keyboard::xkb;

use super::{KylverState, OverviewKeyOutcome};

fn is_overview_passthrough_action(action: &Action) -> bool {
    matches!(
        action,
        Action::LockSession
            | Action::OpenCaptureOverlay { .. }
            | Action::ToggleScreenRecording
            | Action::CycleKeyboardLayout { .. }
            | Action::SetKeyboardLayoutIndex(_)
    ) || kylver_luau::action_allowed_when_locked(action)
}

fn is_overview_passthrough_action_set(actions: &[Action]) -> bool {
    !actions.is_empty() && actions.iter().all(is_overview_passthrough_action)
}

fn overview_command_chord(chord: &KeyChord) -> bool {
    if chord.modifiers.mod_key || chord.modifiers.ctrl {
        return true;
    }
    // Text, including named keysyms such as "space", belongs to the search filter.
    let sym = xkb::keysym_from_name(&chord.key, xkb::KEYSYM_CASE_INSENSITIVE);
    sym.raw() != xkb::keysyms::KEY_NoSymbol && sym.key_char().is_none_or(char::is_control)
}

fn typed_char_from_chord(chord: &KeyChord) -> Option<char> {
    if chord.modifiers.ctrl || chord.modifiers.mod_key {
        return None;
    }
    let mut chars = chord.key.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if ch.is_control() {
        return None;
    }
    Some(if chord.modifiers.shift {
        ch.to_ascii_uppercase()
    } else {
        ch
    })
}

fn single_digit_workspace_or_index(key: &str) -> Option<u8> {
    if key.len() != 1 {
        return None;
    }
    let b = key.as_bytes()[0];
    b.is_ascii_digit().then_some(b - b'0')
}

fn overview_jump_or_swallow(overview: &OverviewState, delta: i32) -> OverviewKeyOutcome {
    if overview.is_filtered() {
        OverviewKeyOutcome::Swallow
    } else {
        OverviewKeyOutcome::Actions(vec![Action::OverviewJumpSection(delta)])
    }
}

fn overview_close_selected_window(overview: &OverviewState) -> OverviewKeyOutcome {
    match overview.selected_item {
        Some(OverviewItemId::Window(sel)) => OverviewKeyOutcome::CloseWindow(sel),
        _ => OverviewKeyOutcome::Swallow,
    }
}

fn overview_mod_digit_outcome(key: &str) -> Option<OverviewKeyOutcome> {
    let digit = single_digit_workspace_or_index(key)?;
    let ws = if digit == 0 { 10 } else { u32::from(digit) };
    Some(OverviewKeyOutcome::Actions(vec![Action::SwitchWorkspace(
        ws,
    )]))
}

fn overview_restore_origin_outcome(can_restore_to_origin: bool) -> OverviewKeyOutcome {
    if can_restore_to_origin {
        OverviewKeyOutcome::Actions(vec![Action::CloseOverview {
            mode: CloseOverviewMode::RestoreToOrigin,
        }])
    } else {
        OverviewKeyOutcome::Swallow
    }
}

fn overview_mod_chord_outcome(
    key: &str,
    modifiers: KeyModifiers,
    overview: &OverviewState,
    can_restore_to_origin: bool,
) -> Option<OverviewKeyOutcome> {
    if !modifiers.mod_key || modifiers.ctrl {
        return None;
    }
    match key {
        "return" | "enter" | "kp_enter" if !modifiers.shift => {
            Some(overview_restore_origin_outcome(can_restore_to_origin))
        }
        "page_up" | "prior" | "u" => Some(overview_jump_or_swallow(overview, -1)),
        "page_down" | "next" | "i" => Some(overview_jump_or_swallow(overview, 1)),
        _ => overview_mod_digit_outcome(key),
    }
}

fn overview_ctrl_chord_outcome(key: &str, modifiers: KeyModifiers) -> Option<OverviewKeyOutcome> {
    if !modifiers.ctrl || modifiers.mod_key {
        return None;
    }
    if let Some(digit) = single_digit_workspace_or_index(key) {
        let idx = if digit == 0 {
            9
        } else {
            usize::from(digit - 1)
        };
        return Some(OverviewKeyOutcome::Actions(vec![
            Action::OverviewSelectIndex(idx),
        ]));
    }
    let action = match key {
        "backspace" | "w" => Action::OverviewFilterPopWord,
        "u" => Action::OverviewFilterClear,
        "h" => Action::OverviewMoveSelection(OverviewDirection::Left),
        "l" => Action::OverviewMoveSelection(OverviewDirection::Right),
        "k" => Action::OverviewMoveSelection(OverviewDirection::Up),
        "j" => Action::OverviewMoveSelection(OverviewDirection::Down),
        "p" => Action::OverviewSelectDelta(-1),
        "n" => Action::OverviewSelectDelta(1),
        _ => return None,
    };
    Some(OverviewKeyOutcome::Actions(vec![action]))
}

fn overview_page_action(
    overview: &OverviewState,
    delta: i32,
    fallback_dir: OverviewDirection,
) -> Action {
    if overview.is_filtered() {
        Action::OverviewMoveSelection(fallback_dir)
    } else {
        Action::OverviewJumpSection(delta)
    }
}

fn overview_select_edge_item(item: Option<&OverviewItemId>) -> OverviewKeyOutcome {
    match item.cloned() {
        Some(target) => OverviewKeyOutcome::Actions(vec![Action::OverviewSelectItem(target)]),
        None => OverviewKeyOutcome::Swallow,
    }
}

fn overview_navigation_outcome(
    key: &str,
    modifiers: KeyModifiers,
    overview: &OverviewState,
) -> Option<OverviewKeyOutcome> {
    let action = match key {
        "iso_left_tab" => Action::OverviewSelectDelta(-1),
        "tab" => Action::OverviewSelectDelta(if modifiers.shift { -1 } else { 1 }),
        "left" => Action::OverviewMoveSelection(OverviewDirection::Left),
        "right" => Action::OverviewMoveSelection(OverviewDirection::Right),
        "up" => Action::OverviewMoveSelection(OverviewDirection::Up),
        "down" => Action::OverviewMoveSelection(OverviewDirection::Down),
        "prior" | "page_up" => overview_page_action(overview, -1, OverviewDirection::Left),
        "next" | "page_down" => overview_page_action(overview, 1, OverviewDirection::Right),
        "home" => return Some(overview_select_edge_item(overview.filtered_items.first())),
        "end" => return Some(overview_select_edge_item(overview.filtered_items.last())),
        _ => return None,
    };
    Some(OverviewKeyOutcome::Actions(vec![action]))
}

fn overview_close_selected_if_unfiltered(overview: &OverviewState) -> OverviewKeyOutcome {
    if overview.filter_query.is_empty() {
        overview_close_selected_window(overview)
    } else {
        OverviewKeyOutcome::Swallow
    }
}

pub(crate) fn overview_can_confirm_empty_preview(overview: &OverviewState) -> bool {
    !overview.is_filtered()
        && overview.selected_item.is_none()
        && overview.selection_notice.is_none()
        && overview.workspace != overview.origin_workspace
}

fn overview_confirm_outcome(
    modifiers: KeyModifiers,
    overview: &OverviewState,
) -> OverviewKeyOutcome {
    if !modifiers.shift && overview.launch_failure.is_some() {
        return OverviewKeyOutcome::Actions(vec![Action::OverviewRetryFailedLaunch]);
    }
    if overview.selected_item.is_none() {
        if !modifiers.shift && overview_can_confirm_empty_preview(overview) {
            return OverviewKeyOutcome::Actions(vec![Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            }]);
        }
        return OverviewKeyOutcome::Swallow;
    }
    let mode = if modifiers.shift {
        CloseOverviewMode::PullToCurrent
    } else {
        CloseOverviewMode::Confirm
    };
    OverviewKeyOutcome::Actions(vec![Action::CloseOverview { mode }])
}

fn overview_escape_outcome(overview: &OverviewState) -> OverviewKeyOutcome {
    let action = if overview.launch_failure.is_some() {
        Action::OverviewDismissLaunchFailure
    } else if !overview.filter_query.is_empty() {
        Action::OverviewFilterClear
    } else if overview.stash_only {
        Action::OverviewSetStashFilter(false)
    } else {
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        }
    };
    OverviewKeyOutcome::Actions(vec![action])
}

fn overview_space_outcome(no_cmd_mods: bool, overview: &OverviewState) -> OverviewKeyOutcome {
    if no_cmd_mods && !overview.filter_query.is_empty() {
        OverviewKeyOutcome::Actions(vec![Action::OverviewFilterAppend(" ".to_owned())])
    } else {
        OverviewKeyOutcome::Swallow
    }
}

fn overview_action_or_edit_outcome(
    key: &str,
    modifiers: KeyModifiers,
    typed_char: Option<char>,
    overview: &OverviewState,
) -> Option<OverviewKeyOutcome> {
    let no_cmd_mods = !modifiers.ctrl && !modifiers.mod_key;
    match key {
        "return" | "enter" | "kp_enter" => Some(overview_confirm_outcome(modifiers, overview)),
        "escape" | "esc" => Some(overview_escape_outcome(overview)),
        "backspace" => Some(if no_cmd_mods {
            OverviewKeyOutcome::Actions(vec![Action::OverviewFilterPop])
        } else {
            OverviewKeyOutcome::Swallow
        }),
        "delete" => Some(overview_close_selected_if_unfiltered(overview)),
        "kp_delete" if typed_char.is_none() => {
            Some(overview_close_selected_if_unfiltered(overview))
        }
        "space" | "spacebar" | "kp_space" => Some(overview_space_outcome(no_cmd_mods, overview)),
        _ => None,
    }
}

fn overview_printable_outcome(
    modifiers: KeyModifiers,
    typed_char: Option<char>,
    overview: &OverviewState,
) -> OverviewKeyOutcome {
    if modifiers.ctrl || modifiers.mod_key {
        return OverviewKeyOutcome::Swallow;
    }
    let Some(ch) = typed_char.filter(|ch| !ch.is_control()) else {
        return OverviewKeyOutcome::Swallow;
    };
    if ch.is_whitespace() && overview.filter_query.is_empty() {
        return OverviewKeyOutcome::Swallow;
    }
    OverviewKeyOutcome::Actions(vec![Action::OverviewFilterAppend(ch.to_string())])
}

enum GuardedOverviewOutcome {
    PassThrough,
    RevealOnly,
    Action(OverviewTargetAction),
}

fn classify_guarded_overview_outcome(outcome: &OverviewKeyOutcome) -> GuardedOverviewOutcome {
    match outcome {
        OverviewKeyOutcome::CloseWindow(_) => {
            GuardedOverviewOutcome::Action(OverviewTargetAction::Close)
        }
        OverviewKeyOutcome::Actions(actions)
            if actions
                .iter()
                .any(|a| matches!(a, Action::ToggleStashSelectedInOverview)) =>
        {
            GuardedOverviewOutcome::Action(OverviewTargetAction::Stash)
        }
        OverviewKeyOutcome::Actions(actions)
            if actions
                .iter()
                .any(|a| matches!(a, Action::OverviewRevealSelected(_))) =>
        {
            GuardedOverviewOutcome::RevealOnly
        }
        _ => GuardedOverviewOutcome::PassThrough,
    }
}

impl KylverState {
    fn dispatch_workflow_chord(&mut self, chord: &KeyChord, locked_media_only: bool) -> bool {
        let ctx = self.workflow_context();
        let Some(actions) =
            self.workflow_registry
                .dispatch_key_with_policy(chord, &ctx, locked_media_only, false)
        else {
            return false;
        };
        for action in actions {
            self.dispatch(action);
        }
        true
    }

    pub(crate) fn is_overview_selected_target_ready(&self) -> bool {
        let overview = self.core.overview();
        if !overview.active {
            return true;
        }
        if !matches!(overview.selected_item, Some(OverviewItemId::Window(_))) {
            return true;
        }
        let scroll = self.reconciler.overview_scroll_offset();
        if !self.core.is_overview_selected_window_in_viewport(scroll) {
            return false;
        }
        if overview.reveal_action.is_some() {
            const SETTLE_EPS: f32 = 0.5;
            return (scroll.0 - overview.camera_x).abs() <= SETTLE_EPS
                && (scroll.1 - overview.camera_y).abs() <= SETTLE_EPS;
        }
        true
    }

    pub(super) fn guard_overview_target_outcome(
        &self,
        outcome: OverviewKeyOutcome,
        is_repeat: bool,
    ) -> OverviewKeyOutcome {
        let target_action = match classify_guarded_overview_outcome(&outcome) {
            GuardedOverviewOutcome::PassThrough => return outcome,
            GuardedOverviewOutcome::RevealOnly => {
                return if is_repeat {
                    OverviewKeyOutcome::Swallow
                } else {
                    outcome
                };
            }
            GuardedOverviewOutcome::Action(action) => action,
        };
        if is_repeat {
            return OverviewKeyOutcome::Swallow;
        }
        if !self.is_overview_selected_target_ready() {
            return OverviewKeyOutcome::Actions(vec![Action::OverviewRevealSelected(
                target_action,
            )]);
        }
        outcome
    }

    fn apply_overview_key_outcome(&mut self, outcome: OverviewKeyOutcome) {
        match outcome {
            OverviewKeyOutcome::Actions(actions) => {
                for action in actions {
                    self.dispatch(action);
                }
            }
            OverviewKeyOutcome::CloseWindow(win_id) => {
                self.core.clear_overview_reveal_action();
                let _ = self.close_window(win_id);
            }
            OverviewKeyOutcome::Swallow => {}
        }
    }

    /// Evaluates `chord` against the active `.luau` workflow plugins (or overview keyboard handler
    /// while overview mode is active) and dispatches any emitted [`Action`]s through the pure Elm
    /// reducer. Returns `true` if the chord was intercepted.
    pub fn trigger_key_chord(&mut self, chord: &KeyChord) -> bool {
        if self.is_session_locked() {
            return self.session_lock.policy.allow_media_keys
                && self.dispatch_workflow_chord(chord, true);
        }
        if self.core.is_overview_active() {
            let raw = self.overview_chord_outcome(chord);
            let outcome = self.guard_overview_target_outcome(raw, false);
            self.apply_overview_key_outcome(outcome);
            return true;
        }
        self.dispatch_workflow_chord(chord, false)
    }

    pub(super) fn overview_chord_outcome(&self, chord: &KeyChord) -> OverviewKeyOutcome {
        if overview_command_chord(chord) {
            let actions = self
                .workflow_registry
                .dispatch_key(chord, &self.workflow_context());
            if let Some(outcome) = actions.and_then(|a| self.overview_workflow_outcome(chord, a)) {
                return outcome;
            }
        }
        self.overview_key_outcome(&chord.key, chord.modifiers, typed_char_from_chord(chord))
    }

    pub(super) fn overview_workflow_outcome(
        &self,
        chord: &KeyChord,
        actions: Vec<Action>,
    ) -> Option<OverviewKeyOutcome> {
        if !overview_command_chord(chord) {
            return None;
        }
        if is_overview_passthrough_action_set(&actions) {
            return Some(OverviewKeyOutcome::Actions(actions));
        }
        self.overview_local_workflow_binding(chord, &actions)
    }

    fn chord_dispatches_overview_action(
        &self,
        chord: &KeyChord,
        ctx: &WorkflowContext,
        matches_action: &impl Fn(&[Action]) -> bool,
    ) -> bool {
        overview_command_chord(chord)
            && self
                .workflow_registry
                .dispatch_key(chord, ctx)
                .is_some_and(|actions| matches_action(&actions))
    }

    fn resolve_overview_action_chord(
        &self,
        action_id: &str,
        matches_action: impl Fn(&[Action]) -> bool,
    ) -> Option<String> {
        let ctx = self.workflow_context();
        if let Some(spec) = builtin_keybind_by_id(action_id) {
            let override_chord = self.workflow_registry.overrides().valid_override(action_id);
            let preferred = override_chord.into_iter().chain([spec.default_chord]);
            for raw in preferred {
                if let Ok(chord) = KeyChord::parse(raw)
                    && self.chord_dispatches_overview_action(&chord, &ctx, &matches_action)
                {
                    return Some(format_key_chord(&chord));
                }
            }
        }
        self.workflow_registry
            .bound_chords()
            .into_iter()
            .find(|chord| self.chord_dispatches_overview_action(chord, &ctx, &matches_action))
            .map(|chord| format_key_chord(&chord))
    }

    pub(crate) fn overview_target_shortcuts(&self) -> kylver_ssd::OverviewTargetShortcuts {
        kylver_ssd::OverviewTargetShortcuts {
            stash: self.resolve_overview_action_chord("window_stash_toggle", |actions| {
                matches!(actions, [Action::StashFocused])
            }),
            close: self.resolve_overview_action_chord("window_close", |actions| {
                matches!(actions, [Action::CloseFocused])
            }),
        }
    }

    fn overview_shortcuts_cache_key(&self) -> (u64, bool) {
        (
            self.workflow_registry.revision(),
            self.core.is_overview_active(),
        )
    }

    pub(crate) fn cached_overview_target_shortcuts(
        &self,
    ) -> Option<&kylver_ssd::OverviewTargetShortcuts> {
        let key = self.overview_shortcuts_cache_key();
        self.overview_shortcuts_cache
            .as_ref()
            .filter(|(cached_key, _)| *cached_key == key)
            .map(|(_, shortcuts)| shortcuts)
    }

    pub(crate) fn refresh_overview_target_shortcuts(
        &mut self,
    ) -> &kylver_ssd::OverviewTargetShortcuts {
        let key = self.overview_shortcuts_cache_key();
        let stale = self
            .overview_shortcuts_cache
            .as_ref()
            .is_none_or(|(cached_key, _)| *cached_key != key);
        if stale {
            #[cfg(test)]
            {
                self.overview_shortcut_resolve_count += 1;
            }
            let shortcuts = self.overview_target_shortcuts();
            self.overview_shortcuts_cache = Some((key, shortcuts));
        }
        match self.overview_shortcuts_cache.as_ref() {
            Some((_, shortcuts)) => shortcuts,
            None => unreachable!("overview shortcuts cache populated above"),
        }
    }

    // Retarget close, overview toggle, and stash bindings to the active overview state/card.
    pub(super) fn overview_local_workflow_binding(
        &self,
        chord: &KeyChord,
        actions: &[Action],
    ) -> Option<OverviewKeyOutcome> {
        if !overview_command_chord(chord) {
            return None;
        }
        match actions {
            [Action::CloseFocused] => Some(overview_close_selected_window(self.core.overview())),
            [Action::ToggleOverview] => {
                Some(OverviewKeyOutcome::Actions(vec![Action::CloseOverview {
                    mode: CloseOverviewMode::Cancel,
                }]))
            }
            [Action::StashFocused] => Some(OverviewKeyOutcome::Actions(vec![
                Action::ToggleStashSelectedInOverview,
            ])),
            _ => None,
        }
    }

    pub(super) fn overview_key_outcome(
        &self,
        raw_key_name: &str,
        modifiers: KeyModifiers,
        typed_char: Option<char>,
    ) -> OverviewKeyOutcome {
        let key = raw_key_name.trim().to_ascii_lowercase();
        let overview = self.core.overview();
        let can_restore_to_origin = overview
            .selected_item
            .as_ref()
            .and_then(OverviewItemId::window_id)
            .and_then(|id| self.core.stash_restore_plan(id))
            .is_some_and(|plan| !plan.destination_missing());

        overview_mod_chord_outcome(&key, modifiers, overview, can_restore_to_origin)
            .or_else(|| overview_ctrl_chord_outcome(&key, modifiers))
            .or_else(|| overview_navigation_outcome(&key, modifiers, overview))
            .or_else(|| overview_action_or_edit_outcome(&key, modifiers, typed_char, overview))
            .unwrap_or_else(|| overview_printable_outcome(modifiers, typed_char, overview))
    }

    pub(super) fn workflow_context(&self) -> WorkflowContext {
        let focused_id = self.core.focused_window();
        let focused_floating = focused_id
            .and_then(|id| self.core.window(id))
            .is_some_and(|w| w.floating);
        WorkflowContext {
            terminal: self.terminal_cmd.clone(),
            focused_id,
            window_count: self.core.window_order().len(),
            master_ratio: self.core.master_ratio(),
            focused_floating,
            active_layout: self.core.active_layout_id().to_owned(),
            overview_active: self.core.is_overview_active(),
        }
    }
}
