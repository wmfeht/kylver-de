// SPDX-License-Identifier: MIT

use super::{Choice, StartMenuAction, StartMenuState};
use kylver_shell_ui::start_menu::{PAGE_STEP, RECENT_FOLDER_ID};

pub(super) struct MenuTargets {
    visible: bool,
    has_appearance: bool,
    has_themes: bool,
    tree_len: usize,
    recent_idx: Option<usize>,
    pinned_len: usize,
    browse_len: usize,
    search_len: usize,
}

impl MenuTargets {
    pub(super) fn capture(s: &StartMenuState) -> Self {
        let recent_idx = s
            .tree_rows
            .iter()
            .position(|r| r.item_id == RECENT_FOLDER_ID);
        Self {
            visible: s.visible,
            has_appearance: s.launcher.menu_tree.get("appearance").is_some(),
            has_themes: s.launcher.menu_tree.get("appearance.themes").is_some(),
            tree_len: s.tree_rows.len(),
            recent_idx,
            pinned_len: s.pinned_tiles.len(),
            browse_len: s.browse_rows.len(),
            search_len: s.search_rows.len(),
        }
    }

    pub(super) fn choices(self) -> Vec<Choice<StartMenuAction>> {
        let mut out = navigation();
        out.extend(snapshot_changes());
        out.extend(commands());
        if self.visible {
            self.add_folders(&mut out);
            self.add_rows(&mut out);
        }
        out
    }

    fn add_folders(&self, out: &mut Vec<Choice<StartMenuAction>>) {
        if self.has_appearance {
            out.push(
                Choice::exact(StartMenuAction::EnterMenuFolder {
                    target: "appearance".to_owned(),
                    origin_id: "appearance".to_owned(),
                })
                .weight(2),
            );
        }
        if self.has_themes {
            out.push(Choice::exact(StartMenuAction::EnterMenuFolder {
                target: "appearance.themes".to_owned(),
                origin_id: "appearance.themes".to_owned(),
            }));
        }
    }

    fn add_rows(&self, out: &mut Vec<Choice<StartMenuAction>>) {
        for idx in 0..self.tree_len.min(6) {
            out.push(Choice::exact(StartMenuAction::ActivateTreeRow(idx)));
            out.push(Choice::exact(StartMenuAction::OpenContextMenuTree(idx)));
            out.push(Choice::exact(StartMenuAction::HoverTreeRow(idx)));
        }
        // Always include the RecentFolder row if present.
        if let Some(recent_idx) = self.recent_idx {
            out.push(Choice::exact(StartMenuAction::ActivateTreeRow(recent_idx)).weight(2));
        }

        for idx in 0..self.pinned_len.min(5) {
            out.push(Choice::exact(StartMenuAction::ActivatePinnedTile(idx)));
            out.push(Choice::exact(StartMenuAction::OpenContextMenuPin(idx)).weight(2));
            out.push(Choice::exact(StartMenuAction::HoverPinnedTile(idx)));
        }
        for idx in 0..self.browse_len.min(4) {
            out.push(Choice::exact(StartMenuAction::ActivateBrowseIndex(idx)));
            out.push(Choice::exact(StartMenuAction::HoverBrowseRow(idx)));
        }
        for idx in 0..self.search_len.min(4) {
            out.push(Choice::exact(StartMenuAction::ActivateSearchIndex(idx)));
            out.push(Choice::exact(StartMenuAction::HoverSearchRow(idx)));
        }
    }
}

fn navigation() -> Vec<Choice<StartMenuAction>> {
    vec![
        Choice::exact(StartMenuAction::Show),
        Choice::exact(StartMenuAction::Hide),
        Choice::exact(StartMenuAction::Dismiss),
        Choice::exact(StartMenuAction::OpenRoute("root".to_owned())),
        Choice::exact(StartMenuAction::OpenRoute("apps".to_owned())).weight(2),
        Choice::exact(StartMenuAction::OpenRoute("windows".to_owned())),
        Choice::exact(StartMenuAction::OpenRoute("recent".to_owned())),
        Choice::exact(StartMenuAction::OpenRoute("appearance".to_owned())).weight(2),
        Choice::exact(StartMenuAction::OpenRoute("appearance.themes".to_owned())).weight(2),
        Choice::exact(StartMenuAction::OpenRoute("session".to_owned())),
        Choice::exact(StartMenuAction::OpenRoute("nonexistent.route".to_owned())),
        Choice::exact(StartMenuAction::ReturnHome),
        Choice::exact(StartMenuAction::NavigateBack).weight(2),
        Choice::exact(StartMenuAction::JumpToBreadcrumb(0)),
        Choice::exact(StartMenuAction::JumpToBreadcrumb(1)),
        Choice::exact(StartMenuAction::JumpToBreadcrumb(99)),
        Choice::exact(StartMenuAction::LeaveMenuFolder).weight(2),
        Choice::exact(StartMenuAction::SetQuery("foot".to_owned())).weight(2),
        Choice::exact(StartMenuAction::SetQuery("   ".to_owned())),
        Choice::exact(StartMenuAction::SetQuery("zzzz-no-match".to_owned())),
        Choice::exact(StartMenuAction::AppendQuery(" a".to_owned())),
        Choice::exact(StartMenuAction::PopQueryChar),
        Choice::exact(StartMenuAction::ClearQuery),
        Choice::exact(StartMenuAction::DeleteQueryWord),
        Choice::exact(StartMenuAction::StepSelection(1)).weight(2),
        Choice::exact(StartMenuAction::StepSelection(-1)).weight(2),
        Choice::exact(StartMenuAction::StepSelection(PAGE_STEP)),
        Choice::exact(StartMenuAction::StepSelection(-PAGE_STEP)),
        Choice::exact(StartMenuAction::ActivateSelected).weight(2),
        Choice::exact(StartMenuAction::ToggleFocusTab).weight(2),
        Choice::exact(StartMenuAction::RightNav).weight(2),
        Choice::exact(StartMenuAction::LeftNav).weight(2),
        Choice::exact(StartMenuAction::CloseContextMenu),
        Choice::exact(StartMenuAction::PinItem("apps.notes".to_owned())),
        Choice::exact(StartMenuAction::PinItem("apps.foot".to_owned())),
        Choice::exact(StartMenuAction::UnpinItem("apps.foot".to_owned())).weight(2),
        Choice::exact(StartMenuAction::UnpinItem("apps.firefox".to_owned())),
    ]
}

fn snapshot_changes() -> Vec<Choice<StartMenuAction>> {
    vec![
        Choice::exact(StartMenuAction::SwitchLayout(true)),
        Choice::exact(StartMenuAction::SwitchLayout(false)),
        Choice::exact(StartMenuAction::SwitchPinnedLayout(true)),
        Choice::exact(StartMenuAction::SwitchPinnedLayout(false)),
        Choice::exact(StartMenuAction::ToggleShowOpenWindows),
        Choice::exact(StartMenuAction::SetMaxRecent(0)),
        Choice::exact(StartMenuAction::SetMaxRecent(2)),
        Choice::exact(StartMenuAction::SetMaxRecent(8)),
        Choice::exact(StartMenuAction::ApplySnapshot {
            drop_apps: true,
            drop_windows: true,
            drop_recent: true,
            clear_pins: true,
            drop_appearance_submenu: true,
            light_theme: true,
            top_bar: true,
        })
        .weight(2),
        Choice::exact(StartMenuAction::ApplySnapshot {
            drop_apps: false,
            drop_windows: false,
            drop_recent: false,
            clear_pins: false,
            drop_appearance_submenu: false,
            light_theme: false,
            top_bar: false,
        })
        .weight(2),
        Choice::exact(StartMenuAction::ApplySnapshot {
            drop_apps: false,
            drop_windows: true,
            drop_recent: false,
            clear_pins: true,
            drop_appearance_submenu: true,
            light_theme: false,
            top_bar: true,
        }),
    ]
}

fn commands() -> Vec<Choice<StartMenuAction>> {
    vec![
        Choice::exact(StartMenuAction::Command {
            action: "toggle".to_owned(),
            arg: None,
        }),
        Choice::exact(StartMenuAction::Command {
            action: "toggle".to_owned(),
            arg: Some("apps".to_owned()),
        }),
        Choice::exact(StartMenuAction::Command {
            action: "toggle".to_owned(),
            arg: Some("themes".to_owned()),
        }),
        Choice::exact(StartMenuAction::Command {
            action: "pin".to_owned(),
            arg: Some("apps.code".to_owned()),
        }),
        Choice::exact(StartMenuAction::Command {
            action: "unpin".to_owned(),
            arg: Some("apps.code".to_owned()),
        }),
    ]
}
