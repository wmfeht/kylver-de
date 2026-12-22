// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::KylverLook;
use kylver_services::{LidCloseAction, PowerButtonAction, PowerTriggerAction};
use rune::El;

use crate::controls::{ChoiceOption, ChoiceSpec, RowSpec, choice_menu, group_card, option_row};

use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

const LID_BATTERY_META: SearchMeta = SearchMeta::new(
    "power-lid-close-battery",
    "Lid close on battery",
    "Action triggered when closing the laptop lid while running on battery.",
    "power lid close battery clamshell suspend lock shutdown nothing",
);
const LID_AC_META: SearchMeta = SearchMeta::new(
    "power-lid-close-ac",
    "Lid close on AC",
    "Action triggered when closing the laptop lid while connected to AC power.",
    "power lid close ac plugged clamshell suspend lock shutdown nothing",
);
const POWER_BUTTON_META: SearchMeta = SearchMeta::new(
    "power-button-action",
    "Power button",
    "Action triggered when pressing the hardware power button.",
    "power button key hardware ask menu lock suspend shutdown nothing",
);

pub(super) fn matches_query(query: &SearchQuery) -> bool {
    LID_BATTERY_META.matches(query)
        || LID_AC_META.matches(query)
        || POWER_BUTTON_META.matches(query)
}

const LID_CHOICES: [PowerTriggerAction; 4] = [
    PowerTriggerAction::Suspend,
    PowerTriggerAction::Lock,
    PowerTriggerAction::Nothing,
    PowerTriggerAction::Shutdown,
];

const BUTTON_CHOICES: [PowerTriggerAction; 5] = [
    PowerTriggerAction::Ask,
    PowerTriggerAction::Lock,
    PowerTriggerAction::Suspend,
    PowerTriggerAction::Shutdown,
    PowerTriggerAction::Nothing,
];

const fn trigger_label(action: PowerTriggerAction) -> &'static str {
    match action {
        PowerTriggerAction::Suspend => "Suspend",
        PowerTriggerAction::Lock => "Lock",
        PowerTriggerAction::Nothing => "Do Nothing",
        PowerTriggerAction::Shutdown => "Shutdown",
        PowerTriggerAction::Hibernate => "Hibernate",
        PowerTriggerAction::Ask => "Ask",
    }
}

const fn trigger_to_lid_close_action(action: PowerTriggerAction) -> LidCloseAction {
    match action {
        PowerTriggerAction::Lock => LidCloseAction::LockOnly,
        PowerTriggerAction::Nothing => LidCloseAction::Ignore,
        PowerTriggerAction::Suspend
        | PowerTriggerAction::Hibernate
        | PowerTriggerAction::Shutdown
        | PowerTriggerAction::Ask => LidCloseAction::LockAndSuspend,
    }
}

const fn trigger_to_power_button_action(action: PowerTriggerAction) -> PowerButtonAction {
    match action {
        PowerTriggerAction::Ask => PowerButtonAction::ShowPowerMenu,
        PowerTriggerAction::Lock => PowerButtonAction::Lock,
        PowerTriggerAction::Suspend | PowerTriggerAction::Hibernate => PowerButtonAction::Suspend,
        PowerTriggerAction::Shutdown => PowerButtonAction::Shutdown,
        PowerTriggerAction::Nothing => PowerButtonAction::Ignore,
    }
}

struct TriggerMenu {
    spec: RowSpec<'static>,
    current: PowerTriggerAction,
    choices: &'static [PowerTriggerAction],
    apply: fn(&mut SettingsState, PowerTriggerAction),
}

impl TriggerMenu {
    fn row(self, state: &SettingsState, menu_layer: &mut Vec<El>) -> El {
        let options = self
            .choices
            .iter()
            .copied()
            .map(|action| {
                ChoiceOption::new(
                    trigger_label(action),
                    self.current == action,
                    move |s, _| (self.apply)(s, action),
                )
            })
            .collect();
        let control = choice_menu(
            state,
            &state.look,
            ChoiceSpec {
                id: Cow::Borrowed(self.spec.key),
                title: Cow::Borrowed(self.spec.title),
                current: trigger_label(self.current).to_owned(),
                disabled: false,
                options,
            },
            menu_layer,
        );
        option_row(&state.look, self.spec, control)
    }
}

pub(super) fn section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let power_cfg = &state.shell_config.power;
    let mut rows = Vec::new();

    if LID_BATTERY_META.matches(query) {
        rows.push(Some(
            TriggerMenu {
                spec: LID_BATTERY_META.row_spec(),
                current: power_cfg.lid_close_battery,
                choices: &LID_CHOICES,
                apply: |s, action| {
                    s.update_shell_config(|cfg| {
                        cfg.power.lid_close_battery = action;
                        cfg.lock.lid_close_action = trigger_to_lid_close_action(action);
                    });
                },
            }
            .row(state, menu_layer),
        ));
    }
    if LID_AC_META.matches(query) {
        rows.push(Some(
            TriggerMenu {
                spec: LID_AC_META.row_spec(),
                current: power_cfg.lid_close_ac,
                choices: &LID_CHOICES,
                apply: |s, action| {
                    s.update_shell_config(|cfg| {
                        cfg.power.lid_close_ac = action;
                    });
                },
            }
            .row(state, menu_layer),
        ));
    }
    if POWER_BUTTON_META.matches(query) {
        rows.push(Some(
            TriggerMenu {
                spec: POWER_BUTTON_META.row_spec(),
                current: power_cfg.power_button,
                choices: &BUTTON_CHOICES,
                apply: |s, action| {
                    s.update_shell_config(|cfg| {
                        cfg.power.power_button = action;
                        cfg.lock.power_button_action = trigger_to_power_button_action(action);
                    });
                },
            }
            .row(state, menu_layer),
        ));
    }

    group_card(look, rows)
}
