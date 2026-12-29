// SPDX-License-Identifier: MIT

use kylver_kit::IconName;
use kylver_services::BarBackgroundMode;
use kylver_tokens::{BAR_BG_COLOR_TOKENS, StyleColorRef, resolve_bar_background_color};
use rune::{El, row};

use crate::controls::{action_button, option_row};
use crate::pages::linked;
use crate::pages::window_styles::{ColorDefaultOption, ColorTriggerSpec, color_menu_trigger};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult};
use crate::state::{ColorLayerTarget, SettingsPage, SettingsState};

pub(super) const BAR_BACKGROUND_COLOR_META: SearchMeta = SearchMeta::new(
    "bar-background-color",
    "Background color",
    "Choose a theme color or custom hex color for the status bar background.",
    "bar background color colour tint custom theme hex reset default",
);

pub(super) fn push_search_hit(
    state: &SettingsState,
    query: &SearchQuery,
    hits: &mut Vec<SearchResult>,
) {
    if !BAR_BACKGROUND_COLOR_META.matches(query) {
        return;
    }
    let mut hit = SearchResult::from_spec(HitSpec {
        id: BAR_BACKGROUND_COLOR_META.id.to_owned(),
        page: SettingsPage::Bar,
        destination: "Bar \u{00B7} Placement".into(),
        title: BAR_BACKGROUND_COLOR_META.label.to_owned(),
        current_value: value_label(state),
        scroll_key: format!("settings-row-{}", BAR_BACKGROUND_COLOR_META.id),
        focus_key: "settings-choice-toggle-bar-background-color".to_owned(),
    });
    if linked::bar_is_transparent(state) {
        hit = hit.with_parent(ParentDependency {
            label: "Background style",
            satisfied: false,
            state_label: "Transparent".into(),
            reason: "Choose Opaque or Glassy to customize bar background color.".into(),
            scroll_key: "settings-row-bar-background".to_owned(),
            focus_key: "settings-bar-background-0".to_owned(),
        });
    }
    hits.push(hit);
}

pub(super) fn value_label(state: &SettingsState) -> String {
    match state.theme_snapshot.tokens.bar_background_color.as_ref() {
        Some(color_ref) => color_ref.display_label(),
        None => "Theme default".to_owned(),
    }
}

pub(super) fn row_el(state: &SettingsState, menu_layer: &mut Vec<El>) -> El {
    let look = &state.look;
    let tokens = &state.theme_snapshot.tokens;
    let bg_mode = state.shell_config.bar.background;
    let disabled = bg_mode == BarBackgroundMode::Transparent;
    let saved_ref = tokens.bar_background_color.as_ref();
    let is_default = saved_ref.is_none();
    let fallback_ref = StyleColorRef::token("surface.bar");
    let current_ref = saved_ref.unwrap_or(&fallback_ref);
    let resolved_rgba = resolve_bar_background_color(tokens).unwrap_or(tokens.surface.bar);
    let theme_name = crate::host::format_theme_display_name(&state.theme_snapshot.active_preset);

    let trigger = color_menu_trigger(
        state,
        ColorTriggerSpec {
            target: ColorLayerTarget::BarBackground,
            current_ref,
            current_label: is_default.then_some("Theme default"),
            resolved_rgba,
            theme_display_name: &theme_name,
            token_entries: BAR_BG_COLOR_TOKENS,
            default_option: Some(ColorDefaultOption {
                label: "Theme default",
                rgba: tokens.surface.bar,
                selected: is_default,
            }),
            disabled,
        },
        menu_layer,
    );

    let control = if !is_default && !disabled {
        row().gap(8.0).items_center().child(trigger).child(
            action_button(
                look,
                "bar-background-color-reset".to_owned(),
                "Reset",
                Some(IconName::RotateCcw),
                false,
                false,
                |s, _| s.set_bar_background_color(None),
            )
            .label("Reset bar background color to theme default"),
        )
    } else {
        trigger
    };

    let mut spec = BAR_BACKGROUND_COLOR_META
        .row_spec()
        .indented()
        .disabled(disabled);
    spec.description = match bg_mode {
        BarBackgroundMode::Opaque => {
            "Solid fill color for the status bar. Choose a theme token or custom hex color."
        }
        BarBackgroundMode::Glassy => {
            "Tint color applied with frosted translucency. Text and icons adapt for readability."
        }
        BarBackgroundMode::Transparent => {
            "No background fill while Background style is Transparent."
        }
    };
    option_row(look, spec, control)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};

    #[test]
    fn bar_background_color_picker_sets_resets_and_handles_transparent_mode() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Bar);

        assert_eq!(state.theme_snapshot.tokens.bar_background_color, None);
        assert_eq!(value_label(&state), "Theme default");

        let token_ref = StyleColorRef::token("surface.elevated");
        state.set_bar_background_color(Some(token_ref.clone()));
        assert_eq!(
            state.theme_snapshot.tokens.bar_background_color,
            Some(token_ref)
        );
        assert_eq!(value_label(&state), "Surface \u{00B7} Elevated");

        let mut tx = rune::Tx::default();
        state.open_custom_color_picker(ColorLayerTarget::BarBackground, &mut tx);
        assert!(state.window_styles_ui.custom_color_modal.is_some());
        state.update_custom_color_hex("#FAFAFA".to_owned());
        state.commit_custom_color_picker(&mut tx);
        assert!(state.window_styles_ui.custom_color_modal.is_none());
        assert_eq!(
            state.theme_snapshot.tokens.bar_background_color,
            Some(StyleColorRef::hex_rgb(0xFA, 0xFA, 0xFA))
        );

        state.set_bar_background(BarBackgroundMode::Transparent);
        let mut hits = Vec::new();
        push_search_hit(&state, &SearchQuery::parse("background color"), &mut hits);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].parent.is_some());
        assert_eq!(
            state.theme_snapshot.tokens.bar_background_color,
            Some(StyleColorRef::hex_rgb(0xFA, 0xFA, 0xFA))
        );
    }

    #[test]
    fn bar_background_color_preview_adapts_across_modes_and_resets() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
        state.set_bar_background_color(Some(StyleColorRef::hex_rgb(0xFA, 0xFA, 0xFA)));

        state.set_bar_background(BarBackgroundMode::Opaque);
        let (opaque_look, opaque_fill, _) = super::super::preview::resolve_preview_surface(&state);
        assert!(opaque_look.is_some());
        assert!((opaque_fill.a - 1.0).abs() < 1e-4);
        assert!(opaque_look.expect("look").text_strong.r < 0.25);

        state.set_bar_background(BarBackgroundMode::Glassy);
        let (glassy_look, glassy_fill, _) = super::super::preview::resolve_preview_surface(&state);
        assert!(glassy_look.is_some());
        assert!(glassy_fill.a >= 0.45 && glassy_fill.a <= 0.90);

        state.set_bar_background(BarBackgroundMode::Transparent);
        let (trans_look, trans_fill, _) = super::super::preview::resolve_preview_surface(&state);
        assert!(trans_look.is_none());
        assert_eq!(trans_fill.a, 0.0);

        state.set_bar_background(BarBackgroundMode::Opaque);
        let mut rt = kylver_shell_core::CpuPanelRuntime::new(
            crate::APP_ID,
            state,
            crate::view,
            (crate::SETTINGS_WIDTH, 1600.0),
            1.0,
        )
        .expect("create CpuPanelRuntime for Bar");
        let commit = rt
            .step_frame(0.0, kylver_protocol::shm_ring::PanelGlassSpec::default())
            .expect("step Bar frame")
            .expect("Bar frame commit");
        assert!(
            rt.runtime()
                .find("settings-choice-toggle-bar-background-color")
                .is_some()
        );
        assert!(rt.runtime().find("bar-background-color-reset").is_some());
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);

        rt.inspect_state(|state| {
            state.arm_reset_bar();
            state.confirm_reset_bar_defaults();
            assert_eq!(state.theme_snapshot.tokens.bar_background_color, None);
        });
    }
}
