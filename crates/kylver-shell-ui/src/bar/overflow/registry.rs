// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverflowActionKind {
    OpenPanel,
    OpenModal,
    ToggleStayAwake,
    StopRecording,
    ReadOnly,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverflowMenuState {
    pub focused_index: Option<usize>,
    pub return_focus_to_trigger: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverflowMenuInput {
    Up,
    Down,
    Home,
    End,
    TabNext,
    TabPrev,
    Activate,
    Escape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverflowMenuEffect {
    None,
    Changed,
    Activate(usize),
    DismissAndReturnFocus,
}

#[must_use]
pub fn reduce_overflow_menu(
    mut state: OverflowMenuState,
    item_count: usize,
    input: OverflowMenuInput,
) -> (OverflowMenuState, OverflowMenuEffect) {
    match input {
        OverflowMenuInput::Escape => {
            state.focused_index = None;
            state.return_focus_to_trigger = true;
            (state, OverflowMenuEffect::DismissAndReturnFocus)
        }
        OverflowMenuInput::Activate => {
            if let Some(idx) = state.focused_index.filter(|&i| i < item_count) {
                state.focused_index = None;
                (state, OverflowMenuEffect::Activate(idx))
            } else {
                (state, OverflowMenuEffect::None)
            }
        }
        nav => {
            let Some(next) = next_focus_index(state.focused_index, item_count, nav) else {
                return (state, OverflowMenuEffect::None);
            };
            let changed = state.focused_index != Some(next);
            state.focused_index = Some(next);
            state.return_focus_to_trigger = false;
            (
                state,
                if changed {
                    OverflowMenuEffect::Changed
                } else {
                    OverflowMenuEffect::None
                },
            )
        }
    }
}

fn next_focus_index(
    current: Option<usize>,
    item_count: usize,
    input: OverflowMenuInput,
) -> Option<usize> {
    if item_count == 0 {
        return None;
    }
    let last = item_count - 1;
    match input {
        OverflowMenuInput::Home => Some(0),
        OverflowMenuInput::End => Some(last),
        OverflowMenuInput::Down | OverflowMenuInput::TabNext => {
            Some(current.map_or(0, |i| if i >= last { 0 } else { i + 1 }))
        }
        OverflowMenuInput::Up | OverflowMenuInput::TabPrev => {
            Some(current.map_or(last, |i| if i == 0 { last } else { i - 1 }))
        }
        OverflowMenuInput::Activate | OverflowMenuInput::Escape => current,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverflowItem {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
    pub action: OverflowActionKind,
}

#[derive(Clone, Debug, Default)]
pub struct BarOverflowRegistry {
    entries: Arc<Mutex<HashMap<String, Vec<OverflowItem>>>>,
    menu_states: Arc<Mutex<HashMap<String, OverflowMenuState>>>,
}

impl BarOverflowRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_items(&self, monitor: &str, items: Vec<OverflowItem>) {
        let len = items.len();
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if items.is_empty() {
            guard.remove(monitor);
        } else {
            guard.insert(monitor.to_owned(), items);
        }
        drop(guard);
        let mut states = self
            .menu_states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = states.get_mut(monitor)
            && state.focused_index.is_some_and(|i| i >= len)
        {
            state.focused_index = len.checked_sub(1);
        }
    }

    #[must_use]
    pub fn items(&self, monitor: &str) -> Vec<OverflowItem> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(monitor)
            .cloned()
            .unwrap_or_default()
    }

    #[must_use]
    pub fn menu_state(&self, monitor: &str) -> OverflowMenuState {
        self.menu_states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(monitor)
            .copied()
            .unwrap_or_default()
    }

    pub fn set_menu_state(&self, monitor: &str, state: OverflowMenuState) {
        self.menu_states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(monitor.to_owned(), state);
    }

    #[must_use]
    pub fn take_focus_return(&self, monitor: &str) -> bool {
        let mut states = self
            .menu_states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(state) = states.get_mut(monitor) else {
            return false;
        };
        std::mem::replace(&mut state.return_focus_to_trigger, false)
    }

    pub fn reset_menu_focus(&self, monitor: &str) {
        let mut states = self
            .menu_states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = states.get_mut(monitor) {
            state.focused_index = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_menu_reducer_navigates_activates_and_returns_focus_on_escape() {
        let state = OverflowMenuState::default();
        let (state, eff) = reduce_overflow_menu(state, 8, OverflowMenuInput::Down);
        assert_eq!(state.focused_index, Some(0));
        assert_eq!(eff, OverflowMenuEffect::Changed);

        let (state, _) = reduce_overflow_menu(state, 8, OverflowMenuInput::Up);
        assert_eq!(state.focused_index, Some(7));

        let (state, _) = reduce_overflow_menu(state, 8, OverflowMenuInput::Home);
        assert_eq!(state.focused_index, Some(0));

        let (state, _) = reduce_overflow_menu(state, 8, OverflowMenuInput::End);
        assert_eq!(state.focused_index, Some(7));

        let (state, eff) = reduce_overflow_menu(state, 8, OverflowMenuInput::Activate);
        assert_eq!(eff, OverflowMenuEffect::Activate(7));
        assert_eq!(state.focused_index, None);

        let (state, eff) = reduce_overflow_menu(state, 8, OverflowMenuInput::Escape);
        assert_eq!(eff, OverflowMenuEffect::DismissAndReturnFocus);
        assert!(state.return_focus_to_trigger);
    }
}
