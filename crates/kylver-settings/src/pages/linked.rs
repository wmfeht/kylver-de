// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::BarBackgroundMode;
use rune::{El, row};

use crate::controls::{BadgeTone, RowSpec, action_button, badge_pill, option_row};
use crate::state::{SettingRowLink, SettingsState};

pub(super) struct LinkTarget {
    pub row: SettingRowLink,
    pub button_key: &'static str,
    pub button_label: &'static str,
}

pub(super) struct SummaryBadge {
    pub label: String,
    pub tone: BadgeTone,
}

impl SummaryBadge {
    pub(super) fn new(label: impl Into<String>, tone: BadgeTone) -> Self {
        Self {
            label: label.into(),
            tone,
        }
    }
}

pub(super) fn summary_row(
    look: &KylverLook,
    spec: RowSpec<'_>,
    badge: SummaryBadge,
    target: LinkTarget,
) -> El {
    let controls = row()
        .gap(8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(badge_pill(look, badge.label, badge.tone))
        .child(action_button(
            look,
            target.button_key.to_owned(),
            target.button_label,
            Some(IconName::ArrowRight),
            false,
            false,
            move |s, tx| {
                s.open_setting_row(target.row, tx);
            },
        ));
    option_row(look, spec, controls)
}

pub(super) fn bar_is_transparent(state: &SettingsState) -> bool {
    state.shell_config.bar.background == BarBackgroundMode::Transparent
}

pub(super) fn bar_inherits_shell_decorations(state: &SettingsState) -> bool {
    state.shell_config.bar.floating
        && state
            .theme_snapshot
            .tokens
            .effects
            .shell_inherit_decorations
}

pub(super) fn bar_decoration_override_active(state: &SettingsState) -> bool {
    state.theme_snapshot.tokens.effects.bar_decoration_effects
        || bar_inherits_shell_decorations(state)
}

fn bar_flag_effective(
    state: &SettingsState,
    inherited_label: &'static str,
    enabled: bool,
) -> (&'static str, BadgeTone) {
    if bar_is_transparent(state) {
        ("Hidden (Transparent)", BadgeTone::Muted)
    } else if bar_inherits_shell_decorations(state) {
        (inherited_label, BadgeTone::Accent)
    } else if enabled {
        ("On", BadgeTone::Accent)
    } else {
        ("Off", BadgeTone::Muted)
    }
}

pub(super) fn bar_deco_effective(state: &SettingsState) -> (&'static str, BadgeTone) {
    bar_flag_effective(
        state,
        "On (Inherited \u{00B7} Floating)",
        state.theme_snapshot.tokens.effects.bar_decoration_effects,
    )
}

pub(super) fn bar_border_effective(state: &SettingsState) -> (&'static str, BadgeTone) {
    bar_flag_effective(
        state,
        "Inherited (Floating)",
        state.theme_snapshot.tokens.effects.bar_border,
    )
}

pub(super) fn bar_effect_effective(
    state: &SettingsState,
    parent_on: bool,
    parent_name: &'static str,
    bar_on: bool,
) -> (String, BadgeTone) {
    if bar_is_transparent(state) {
        return ("Hidden (Transparent)".to_owned(), BadgeTone::Muted);
    }
    if bar_decoration_override_active(state) {
        return ("Overridden by decoration".to_owned(), BadgeTone::Warning);
    }
    if !parent_on {
        return (format!("Off ({parent_name} off)"), BadgeTone::Muted);
    }
    if bar_on {
        ("On".to_owned(), BadgeTone::Accent)
    } else {
        ("Off".to_owned(), BadgeTone::Muted)
    }
}

pub(super) fn notification_chime_effective(state: &SettingsState) -> (&'static str, BadgeTone) {
    if !state.shell_config.notifications.sound_enabled {
        ("Off", BadgeTone::Muted)
    } else if state.diagnostics.notifications_status.dnd {
        ("On (DND active)", BadgeTone::Warning)
    } else {
        ("On", BadgeTone::Accent)
    }
}
