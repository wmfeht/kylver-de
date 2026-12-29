// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_tokens::{WindowStyleField, WindowStyleState};
use rune::{El, row, text};

use crate::controls::{action_button, row_desc_font};
use crate::host::format_theme_display_name;
use crate::state::SettingsState;

pub(super) struct FooterSpec<'a> {
    pub(super) look: &'a KylverLook,
    pub(super) linked: bool,
    pub(super) selected: WindowStyleState,
    pub(super) overridden: &'a [WindowStyleField],
    pub(super) theme_name: &'a str,
}

pub(super) fn editor_footer(spec: FooterSpec<'_>) -> El {
    if spec.linked {
        return linked_editor_footer(spec.look);
    }
    let summary = override_summary_text(spec.overridden, spec.theme_name);
    let mut footer = footer_row_base(spec.look, IconName::Check, summary);
    if !spec.overridden.is_empty() {
        let reset_label = format!("Reset {} to theme", spec.selected.label());
        footer = footer.child(action_button(
            spec.look,
            "window-styles-reset-state".to_owned(),
            reset_label,
            None,
            false,
            false,
            |s, _| s.reset_selected_window_style(),
        ));
    }
    footer
}

fn linked_editor_footer(look: &KylverLook) -> El {
    footer_row_base(
        look,
        IconName::GitBranch,
        "Changes to At rest apply here. Turn off inheritance to restore your previous settings."
            .to_owned(),
    )
    .child(action_button(
        look,
        "window-styles-edit-at-rest".to_owned(),
        "Edit At rest",
        None,
        false,
        false,
        |s, tx| {
            s.edit_at_rest_style();
            tx.focus("window-styles-tab-at_rest", true);
        },
    ))
}

fn footer_row_base(look: &KylverLook, icon: IconName, message: String) -> El {
    let c = &look.kit.c;
    row()
        .key("window-styles-footer")
        .w_full()
        .pt(16.0)
        .gap(12.0)
        .items_center()
        .flex_wrap()
        .child(
            row()
                .grow(1.0)
                .min_w(220.0)
                .gap(8.0)
                .items_center()
                .child(look.icon_el(icon, 14.0, c.text_muted))
                .child(
                    text(message)
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap()
                        .grow(1.0),
                ),
        )
}

fn override_summary_text(overridden: &[WindowStyleField], theme_name: &str) -> String {
    match overridden.len() {
        0 => {
            format!("All values follow {theme_name}. Editing a value overrides it for this state.")
        }
        1 => format!(
            "Only the {} is overridden. Other values follow {theme_name}.",
            overridden[0].label()
        ),
        n => format!("{n} values are overridden. Other values follow {theme_name}."),
    }
}

pub(super) fn active_theme_label(state: &SettingsState) -> String {
    let slug = &state.theme_snapshot.active_preset;
    state
        .theme_catalog
        .iter()
        .find(|e| e.slug == *slug)
        .map(|e| e.name.clone())
        .unwrap_or_else(|| format_theme_display_name(slug))
}
