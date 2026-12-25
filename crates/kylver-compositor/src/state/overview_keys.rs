// SPDX-License-Identifier: MIT

//! Overview keyboard command/filter mapping and workflow chord dispatch on [`KylverState`].

use kylver_core::{
    Action, CloseOverviewMode, KeyChord, KeyModifiers, OverviewDirection, OverviewItemId,
    OverviewState,
};
use kylver_luau::WorkflowContext;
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

fn overview_mod_chord_outcome(
    key: &str,
    modifiers: KeyModifiers,
    overview: &OverviewState,
) -> Option<OverviewKeyOutcome> {
    if !modifiers.mod_key {
        return None;
    }
    if key == "o" {
        return Some(OverviewKeyOutcome::Actions(vec![Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        }]));
    }
    if modifiers.ctrl {
        return None;
    }
    match key {
        "s" if !modifiers.shift => Some(OverviewKeyOutcome::Actions(vec![
            Action::ToggleStashSelectedInOverview,
        ])),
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

fn overview_confirm_outcome(
    modifiers: KeyModifiers,
    overview: &OverviewState,
) -> OverviewKeyOutcome {
    if overview.selected_item.is_none() {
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
    let action = if overview.filter_query.is_empty() {
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        }
    } else {
        Action::OverviewFilterClear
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

    fn apply_overview_key_outcome(&mut self, outcome: OverviewKeyOutcome) {
        match outcome {
            OverviewKeyOutcome::Actions(actions) => {
                for action in actions {
                    self.dispatch(action);
                }
            }
            OverviewKeyOutcome::CloseWindow(win_id) => {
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
            let outcome = self.overview_chord_outcome(chord);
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
        self.overview_close_binding(chord, &actions)
    }

    // Retarget the active close binding to the selected card, not the focused client.
    pub(super) fn overview_close_binding(
        &self,
        chord: &KeyChord,
        actions: &[Action],
    ) -> Option<OverviewKeyOutcome> {
        (matches!(actions, [Action::CloseFocused]) && overview_command_chord(chord))
            .then(|| overview_close_selected_window(self.core.overview()))
    }

    pub(super) fn overview_key_outcome(
        &self,
        raw_key_name: &str,
        modifiers: KeyModifiers,
        typed_char: Option<char>,
    ) -> OverviewKeyOutcome {
        let key = raw_key_name.trim().to_ascii_lowercase();
        let overview = self.core.overview();

        overview_mod_chord_outcome(&key, modifiers, overview)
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
