// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::MAX_RECENT_LIMIT;
use rune::{Color, El, col, row, text};

use crate::controls::{
    BadgeTone, action_button, badge_pill, body_font, group_card, option_row, row_desc_font,
    section_heading, switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, stepper_focus_key};
use crate::state::{SettingsPage, SettingsState};

mod drag;
mod hidden;
mod layout;
mod pins;
mod stepper;

pub use drag::{
    ActivePinnedItemDrag, PIN_DRAG_ACTIVATE_THRESHOLD_PX, PinDropTarget, PinnedItemDragState,
};
use hidden::{HIDDEN_ITEMS_META, hidden_item_matches, hidden_items_heading, hidden_items_section};
pub use layout::apply_menu_backdrop_dim;
use layout::{layout_section, search_results_section};
pub use pins::{
    PIN_FILTER_EDIT_KEY, pin_move_down_key, pin_move_up_key, pin_shortcut_slots, pinned_move_bounds,
};
use pins::{
    PINNED_ITEMS_META, pinned_item_matches, pinned_items_footer, pinned_items_heading,
    pinned_items_section,
};

pub const SEARCH_KEYWORDS: &str = "launcher open windows recent files max top inset auto custom pixels backdrop dim dimming scrim darken transparency opaque blur frosted glass calculator math run program direct arguments command runner prefix confirm power safety history clear command-history.json pins.toml pin unpin reorder move drag hidden restore unhide reload providers apps desktop";

const OPEN_WINDOWS_META: SearchMeta = SearchMeta::new(
    "launcher-show-open-windows",
    "Show open windows",
    "",
    "launcher show open windows search results switch include live compositor",
);
const RECENT_FILES_META: SearchMeta = SearchMeta::new(
    "launcher-max-recent",
    "Max recent files",
    "Index up to 50 recently used files.",
    "launcher max recent files search results history count recently-used.xbel 0-50",
);
const AUTO_INSET_META: SearchMeta = SearchMeta::new(
    "launcher-top-inset-auto",
    "Automatic top inset from bar",
    "Use the bar height. Turn this off to edit your saved inset.",
    "launcher automatic top inset bar height clearance",
);
const CUSTOM_INSET_META: SearchMeta = SearchMeta::new(
    "launcher-top-inset-custom",
    "Custom top inset",
    "Distance from the top of the screen (0\u{2013}120 px).",
    "launcher custom top inset pixels offset margin vertical clearance 120 px",
);
const MENU_DIM_META: SearchMeta = SearchMeta::new(
    "menu-backdrop-dim",
    "Menu backdrop dimming",
    "",
    "launcher menu backdrop dimming scrim darken overlay intensity 0-100",
);
const TRANSPARENCY_META: SearchMeta = SearchMeta::new(
    "launcher-transparency",
    "Launcher transparency",
    "Follow global Appearance transparency and frosted glass. Turn off for an opaque surface without blur.",
    "launcher transparency opaque blur frosted glass appearance surface",
);
const CALCULATOR_META: SearchMeta = SearchMeta::new(
    "launcher-enable-calculator",
    "Inline Calculator",
    "Evaluate arithmetic expressions directly inside launcher search results.",
    "launcher inline calculator math expression evaluate providers",
);
const COMMAND_RUNNER_META: SearchMeta = SearchMeta::new(
    "launcher-enable-command-runner",
    "Run a program (> prefix)",
    "Directly launch a program with parsed arguments by prefixing queries with `>`. No shell is used, so pipes, redirection, and shell expansion are not applied automatically.",
    "launcher run program command runner prefix execute arguments direct path completions providers",
);
const CONFIRM_POWER_META: SearchMeta = SearchMeta::new(
    "launcher-confirm-power-actions",
    "Confirm Destructive Power Actions",
    "Require confirmation before executing Suspend, Log Out, Reboot, or Shut Down from the launcher. Lock runs immediately.",
    "launcher confirm destructive power actions suspend logout reboot shutdown safety",
);
const CLEAR_HISTORY_META: SearchMeta = SearchMeta::new(
    "launcher-clear-command-history",
    "Saved run history",
    "Stores up to 100 recently run program lines (arguments, terminal mode, run count, and last-run time) in command-history.json. Clearing removes all entries immediately.",
    "launcher clear saved run command runner history reset command-history.json",
);
const RELOAD_PROVIDERS_META: SearchMeta = SearchMeta::new(
    "launcher-reload",
    "Reload launcher providers",
    "Re-scan .desktop applications, pins.toml, and recently-used.xbel immediately.",
    "reload providers desktop apps pins recent xbel refresh",
);

const STATIC_METAS: &[SearchMeta] = &[
    OPEN_WINDOWS_META,
    RECENT_FILES_META,
    AUTO_INSET_META,
    CUSTOM_INSET_META,
    MENU_DIM_META,
    TRANSPARENCY_META,
    CALCULATOR_META,
    COMMAND_RUNNER_META,
    CONFIRM_POWER_META,
    CLEAR_HISTORY_META,
    PINNED_ITEMS_META,
    HIDDEN_ITEMS_META,
    RELOAD_PROVIDERS_META,
];

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() || STATIC_METAS.iter().any(|meta| meta.matches(query)) {
        return true;
    }
    if state
        .pinned_items
        .iter()
        .any(|item| pinned_item_matches(item, query))
    {
        return true;
    }
    state
        .launcher_ui
        .hidden_items
        .iter()
        .any(|item| hidden_item_matches(item, query))
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = search_results_section(state, look, &query) {
        out.push(section_heading(look, "SEARCH RESULTS", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = layout_section(state, look, &query) {
        out.push(section_heading(look, "LAYOUT & APPEARANCE", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = pinned_items_section(state, look, &query, menu_layer) {
        out.push(pinned_items_heading(state, look, first));
        first = false;
        out.push(card);
        out.push(pinned_items_footer(look));
    }

    if let Some(card) = hidden_items_section(state, look, &query) {
        out.push(hidden_items_heading(state, look, first));
        first = false;
        out.push(card);
    }

    if let Some(card) = providers_safety_section(state, look, &query) {
        out.push(section_heading(look, "ENHANCED PROVIDERS & SAFETY", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = provider_diagnostics_section(state, look) {
        out.push(section_heading(look, "PROVIDER DIAGNOSTICS", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = sources_section(look, &query) {
        out.push(section_heading(look, "MENU SOURCES", first));
        out.push(card);
    }

    out
}

fn launcher_hit(meta: SearchMeta, dest: &'static str, value: String, focus: &str) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: meta.id.to_owned(),
        page: SettingsPage::Launcher,
        destination: dest.into(),
        title: meta.label.to_owned(),
        current_value: value,
        scroll_key: format!("settings-row-{}", meta.id),
        focus_key: focus.to_owned(),
    })
}

const CUSTOM_INSET_MAX_PX: f64 = 120.0;

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    push_layout_hits(state, query, &mut hits);
    push_provider_hits(state, query, &mut hits);
    hits
}

fn push_custom_inset_hit(state: &SettingsState, hits: &mut Vec<SearchResult>) {
    let cfg = &state.shell_config.launcher;
    let value = if cfg.top_inset_auto {
        format!("{:.0} px (Auto on)", cfg.top_inset_px)
    } else {
        format!("{:.0} px", cfg.top_inset_px)
    };
    hits.push(
        launcher_hit(
            CUSTOM_INSET_META,
            "Launcher \u{00B7} Layout",
            value,
            &stepper_focus_key(
                "launcher-top-inset-px",
                f64::from(cfg.top_inset_px),
                CUSTOM_INSET_MAX_PX,
            ),
        )
        .with_parent(ParentDependency {
            label: "Automatic top inset from bar",
            satisfied: !cfg.top_inset_auto,
            state_label: crate::search_results::on_off(cfg.top_inset_auto).into(),
            reason: "Turn off Automatic top inset from bar to edit the manual inset.".into(),
            scroll_key: "settings-row-launcher-top-inset-auto".to_owned(),
            focus_key: "settings-switch-launcher-top-inset-auto".to_owned(),
        }),
    );
}

fn push_layout_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    let cfg = &state.shell_config.launcher;
    if OPEN_WINDOWS_META.matches(query) {
        hits.push(launcher_hit(
            OPEN_WINDOWS_META,
            "Launcher \u{00B7} Search Results",
            on_off(cfg.show_open_windows).to_owned(),
            "settings-switch-launcher-show-open-windows",
        ));
    }
    if RECENT_FILES_META.matches(query) {
        hits.push(launcher_hit(
            RECENT_FILES_META,
            "Launcher \u{00B7} Search Results",
            cfg.max_recent.to_string(),
            &stepper_focus_key(
                "launcher-max-recent",
                cfg.max_recent as f64,
                MAX_RECENT_LIMIT as f64,
            ),
        ));
    }
    if AUTO_INSET_META.matches(query) {
        hits.push(launcher_hit(
            AUTO_INSET_META,
            "Launcher \u{00B7} Layout",
            on_off(cfg.top_inset_auto).to_owned(),
            "settings-switch-launcher-top-inset-auto",
        ));
    }
    if CUSTOM_INSET_META.matches(query) {
        push_custom_inset_hit(state, hits);
    }
    if MENU_DIM_META.matches(query) {
        hits.push(launcher_hit(
            MENU_DIM_META,
            "Launcher \u{00B7} Layout",
            format!("{}%", cfg.backdrop_dim),
            "launcher-menu-backdrop-dim",
        ));
    }
    if TRANSPARENCY_META.matches(query) {
        hits.push(launcher_hit(
            TRANSPARENCY_META,
            "Launcher \u{00B7} Layout",
            on_off(cfg.transparency).to_owned(),
            "settings-switch-launcher-transparency",
        ));
    }
}

fn push_provider_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    let cfg = &state.shell_config.launcher;
    let switches = [
        (CALCULATOR_META, cfg.enable_calculator),
        (COMMAND_RUNNER_META, cfg.enable_command_runner),
        (
            CONFIRM_POWER_META,
            state.shell_config.power_confirm_policy().enabled,
        ),
    ];
    for (meta, enabled) in switches {
        if meta.matches(query) {
            hits.push(launcher_hit(
                meta,
                "Launcher \u{00B7} Providers",
                on_off(enabled).to_owned(),
                &format!("settings-switch-{}", meta.id),
            ));
        }
    }
    if CLEAR_HISTORY_META.matches(query) {
        hits.push(launcher_hit(
            CLEAR_HISTORY_META,
            "Launcher \u{00B7} Providers",
            "Action".to_owned(),
            "launcher-clear-command-history-btn",
        ));
    }
    push_hidden_items_hit(state, query, hits);
    if RELOAD_PROVIDERS_META.matches(query) {
        hits.push(launcher_hit(
            RELOAD_PROVIDERS_META,
            "Launcher \u{00B7} Sources",
            "Action".to_owned(),
            "launcher-reload-providers",
        ));
    }
}

fn push_hidden_items_hit(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    if !HIDDEN_ITEMS_META.matches(query) {
        return;
    }
    let count = state.launcher_ui.hidden_items.len();
    let value = if count == 0 {
        "None".to_owned()
    } else {
        format!("{count} hidden")
    };
    let focus = if count == 0 {
        "launcher-hidden-empty"
    } else {
        "launcher-restore-all-hidden"
    };
    hits.push(launcher_hit(
        HIDDEN_ITEMS_META,
        "Launcher \u{00B7} Hidden items",
        value,
        focus,
    ));
}

struct DiagnosticRowSpec {
    key: String,
    icon: IconName,
    icon_color: Color,
    title: String,
    detail: String,
    badge: (&'static str, BadgeTone),
}

fn diagnostic_row(look: &KylverLook, spec: DiagnosticRowSpec) -> El {
    let kit = &look.kit;
    row()
        .key(spec.key)
        .role("status")
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .child(look.icon_el(spec.icon, 16.0, spec.icon_color))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(spec.title)
                        .font(body_font(look))
                        .color(kit.c.text_strong),
                )
                .child(
                    text(spec.detail)
                        .font(row_desc_font(look))
                        .color(kit.c.text_muted),
                ),
        )
        .child(badge_pill(look, spec.badge.0, spec.badge.1))
}

fn provider_diagnostics_section(state: &SettingsState, look: &KylverLook) -> Option<El> {
    let diag = state.host.launcher_provider_diagnostics();
    if diag.is_empty() {
        return None;
    }
    let kit = &look.kit;
    let mut rows = Vec::new();
    for conflict in &diag.conflicts {
        rows.push(Some(diagnostic_row(
            look,
            DiagnosticRowSpec {
                key: format!("settings-launcher-conflict-{}", conflict.predicate),
                icon: IconName::Warning,
                icon_color: kit.c.warning.icon,
                title: format!(
                    "Conflict on {} ({})",
                    conflict.display_trigger, conflict.predicate
                ),
                detail: format!(
                    "Claimed by {} · Using {}",
                    conflict.provider_ids.join(", "),
                    conflict.fallback.description()
                ),
                badge: ("CONFLICT", BadgeTone::Warning),
            },
        )));
    }
    for err in &diag.errors {
        rows.push(Some(diagnostic_row(
            look,
            DiagnosticRowSpec {
                key: format!("settings-launcher-error-{}", err.provider_id),
                icon: IconName::Error,
                icon_color: kit.c.danger.icon,
                title: format!("Provider error: {}", err.provider_id),
                detail: err.message.clone(),
                badge: ("ERROR", BadgeTone::Danger),
            },
        )));
    }
    group_card(look, rows)
}

fn providers_safety_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let cfg = &state.shell_config.launcher;
    let mut rows = Vec::new();

    if CALCULATOR_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            CALCULATOR_META.row_spec(),
            cfg.enable_calculator,
            |s, on, _| {
                s.update_shell_config(|shell| shell.launcher.enable_calculator = on);
            },
        )));
    }

    if COMMAND_RUNNER_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            COMMAND_RUNNER_META.row_spec(),
            cfg.enable_command_runner,
            |s, on, _| {
                s.update_shell_config(|shell| shell.launcher.enable_command_runner = on);
            },
        )));
    }

    if CLEAR_HISTORY_META.matches(query) {
        rows.push(Some(clear_history_row(look)));
    }

    if CONFIRM_POWER_META.matches(query) {
        rows.push(Some(confirm_power_row(state, look)));
    }
    group_card(look, rows)
}

fn on_off(enabled: bool) -> &'static str {
    if enabled { "on" } else { "off" }
}

fn confirm_power_description(state: &SettingsState) -> String {
    let policy = state.shell_config.power_confirm_policy();
    if !policy.has_conflict {
        return CONFIRM_POWER_META.description.to_owned();
    }
    let overrides = policy
        .extension_overrides
        .iter()
        .map(|(ext_id, enabled)| format!("{ext_id}={}", on_off(*enabled)))
        .collect::<Vec<_>>()
        .join(", ");
    let effective = if policy.enabled { "On" } else { "Off" };
    let launcher_state = on_off(policy.launcher_enabled);
    format!(
        "{} Effective policy: {effective} (launcher={launcher_state}; extension overrides: {overrides}; toggling clears extension overrides).",
        CONFIRM_POWER_META.description
    )
}

fn confirm_power_row(state: &SettingsState, look: &KylverLook) -> El {
    let policy = state.shell_config.power_confirm_policy();
    let description = confirm_power_description(state);
    let mut spec = CONFIRM_POWER_META.row_spec();
    spec.description = &description;
    switch_row(look, spec, policy.enabled, |s, on, _| {
        s.update_shell_config(|shell| shell.set_confirm_power_actions(on));
    })
}

fn clear_history_row(look: &KylverLook) -> El {
    let btn = action_button(
        look,
        "launcher-clear-command-history-btn".to_owned(),
        "Clear Run History",
        Some(IconName::Trash),
        false,
        false,
        |s, _| s.clear_command_history(),
    );
    option_row(look, CLEAR_HISTORY_META.row_spec().indented(), btn)
}

fn sources_section(look: &KylverLook, query: &SearchQuery) -> Option<El> {
    if !RELOAD_PROVIDERS_META.matches(query) {
        return None;
    }
    let btn = action_button(
        look,
        "launcher-reload-providers".to_owned(),
        "Reload providers",
        Some(IconName::Refresh),
        true,
        false,
        |s, _| s.reload_launcher(),
    );
    group_card(
        look,
        vec![Some(option_row(
            look,
            RELOAD_PROVIDERS_META.row_spec(),
            btn,
        ))],
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::pins::{PinGlyphTarget, pin_glyph_target};
    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost, PinnedItemSummary};
    use crate::state::{SettingsPage, SettingsState};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    #[test]
    fn providers_safety_switches_and_clear_command_history_persist() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Launcher);

        assert!(state.shell_config.launcher.enable_calculator);
        assert!(state.shell_config.launcher.enable_command_runner);
        assert!(state.shell_config.launcher.confirm_power_actions);

        state.update_shell_config(|cfg| {
            cfg.launcher.enable_calculator = false;
            cfg.launcher.enable_command_runner = false;
            cfg.launcher.confirm_power_actions = false;
        });

        assert!(!state.shell_config.launcher.enable_calculator);
        assert!(!state.shell_config.launcher.enable_command_runner);
        assert!(!state.shell_config.launcher.confirm_power_actions);
        let saved = host.shell_config();
        assert!(!saved.launcher.enable_calculator);
        assert!(!saved.launcher.enable_command_runner);
        assert!(!saved.launcher.confirm_power_actions);

        state.clear_command_history();
        assert_eq!(host.command_history_clears(), 1);
        assert!(
            state
                .status_banner
                .as_deref()
                .is_some_and(|b| b.contains("command history"))
        );

        // Search matching covers all enhanced provider & safety keywords.
        for word in ["calculator", "command runner", "confirm", "history"] {
            assert!(matches_search(&state, word), "must match `{word}`");
            state.search_query.replace_text(word.to_owned());
            assert!(
                !build(&state, &mut Vec::new()).is_empty(),
                "must render for `{word}`"
            );
        }
        for word in SEARCH_KEYWORDS.split_whitespace() {
            assert!(matches_search(&state, word), "must match `{word}`");
            state.search_query.replace_text(word.to_owned());
            assert!(
                !build(&state, &mut Vec::new()).is_empty(),
                "must render for `{word}`"
            );
        }
    }

    #[test]
    fn confirm_power_description_shows_conflicts_and_resolves_via_set_helper() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Launcher);

        state.update_shell_config(|cfg| {
            let _ = cfg.extensions.set_extension_setting(
                "kylver.menu-dialog",
                kylver_services::POWER_CONFIRM_SETTING_KEY,
                serde_json::json!(false),
            );
        });
        let policy = state.shell_config.power_confirm_policy();
        assert!(policy.enabled);
        assert!(policy.launcher_enabled);
        assert!(policy.has_conflict);
        let desc = confirm_power_description(&state);
        assert!(
            desc.contains(
                "Effective policy: On (launcher=on; extension overrides: kylver.menu-dialog=off; toggling clears extension overrides)."
            ),
            "desc={desc}"
        );

        state.update_shell_config(|cfg| {
            cfg.set_confirm_power_actions(false);
            let _ = cfg.extensions.set_extension_setting(
                "kylver.power",
                kylver_services::POWER_CONFIRM_SETTING_KEY,
                serde_json::json!(true),
            );
        });
        let ext_on_policy = state.shell_config.power_confirm_policy();
        assert!(ext_on_policy.enabled);
        assert!(!ext_on_policy.launcher_enabled);
        assert!(ext_on_policy.has_conflict);
        let ext_on_desc = confirm_power_description(&state);
        assert!(
            ext_on_desc.contains(
                "Effective policy: On (launcher=off; extension overrides: kylver.power=on; toggling clears extension overrides)."
            ),
            "desc={ext_on_desc}"
        );

        state.update_shell_config(|cfg| {
            cfg.set_confirm_power_actions(false);
        });
        let resolved = state.shell_config.power_confirm_policy();
        assert!(!resolved.enabled);
        assert!(!resolved.has_conflict);
        assert!(resolved.extension_overrides.is_empty());
        assert_eq!(
            confirm_power_description(&state),
            CONFIRM_POWER_META.description
        );

        assert!(matches_search(&state, "suspend"));
    }

    #[test]
    fn headless_cpu_panel_runtime_renders_updated_launcher_page() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::Launcher);

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for Launcher");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step Launcher page frame")
            .expect("Launcher page frame commit");
        assert!(commit.instance_count > 10);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }

    #[test]
    fn stepper_hits_target_dec_button_at_max_value() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Launcher);
        state.shell_config.launcher.top_inset_auto = false;
        state.shell_config.launcher.max_recent = MAX_RECENT_LIMIT - 1;
        state.shell_config.launcher.top_inset_px = CUSTOM_INSET_MAX_PX as f32 - 1.0;

        let recent_below = search_hits(&state, &SearchQuery::parse("recent"))
            .into_iter()
            .find(|r| r.id == RECENT_FILES_META.id)
            .expect("missing recent hit");
        let inset_below = search_hits(&state, &SearchQuery::parse("custom"))
            .into_iter()
            .find(|r| r.id == CUSTOM_INSET_META.id)
            .expect("missing custom inset hit");
        assert_eq!(recent_below.focus_key, "launcher-max-recent-inc");
        assert_eq!(inset_below.focus_key, "launcher-top-inset-px-inc");

        state.shell_config.launcher.max_recent = MAX_RECENT_LIMIT;
        state.shell_config.launcher.top_inset_px = CUSTOM_INSET_MAX_PX as f32;
        let recent_max = search_hits(&state, &SearchQuery::parse("recent"))
            .into_iter()
            .find(|r| r.id == RECENT_FILES_META.id)
            .expect("missing max recent hit");
        let inset_max = search_hits(&state, &SearchQuery::parse("custom"))
            .into_iter()
            .find(|r| r.id == CUSTOM_INSET_META.id)
            .expect("missing max custom inset hit");
        assert_eq!(recent_max.focus_key, "launcher-max-recent-dec");
        assert_eq!(inset_max.focus_key, "launcher-top-inset-px-dec");
    }

    #[test]
    fn run_a_program_description_explains_direct_exec_and_keeps_history_adjacent() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Launcher);
        state.shell_config.launcher.enable_command_runner = false;

        assert_eq!(COMMAND_RUNNER_META.label, "Run a program (> prefix)");
        assert!(
            COMMAND_RUNNER_META
                .description
                .contains("Directly launch a program with parsed arguments")
        );
        assert!(COMMAND_RUNNER_META.description.contains("No shell"));
        assert!(COMMAND_RUNNER_META.description.contains("pipes"));
        assert!(COMMAND_RUNNER_META.description.contains("redirection"));
        assert!(COMMAND_RUNNER_META.description.contains("shell expansion"));

        assert!(CLEAR_HISTORY_META.description.contains("100"));
        assert!(
            CLEAR_HISTORY_META
                .description
                .contains("command-history.json")
        );
        assert!(CLEAR_HISTORY_META.description.contains("arguments"));
        assert!(CLEAR_HISTORY_META.description.contains("terminal mode"));
        assert!(CLEAR_HISTORY_META.description.contains("run count"));
        assert!(CLEAR_HISTORY_META.description.contains("last-run time"));

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for Launcher");
        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step Launcher page frame")
            .expect("Launcher page frame commit");
        let layout = rt.runtime();
        let runner_pos = layout
            .find("settings-row-launcher-enable-command-runner")
            .expect("run a program row");
        let history_pos = layout
            .find("settings-row-launcher-clear-command-history")
            .expect("saved run history row must stay visible when disabled");
        let confirm_pos = layout
            .find("settings-row-launcher-confirm-power-actions")
            .expect("confirm power row");
        assert!(
            runner_pos.1 < history_pos.1 && history_pos.1 < confirm_pos.1,
            "history row ({history_pos:?}) must sit directly below Run a program ({runner_pos:?}) and above confirm power ({confirm_pos:?})"
        );
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }

    #[test]
    fn pin_glyph_falls_back_to_resolved_app_icon_before_placeholder() {
        let color_only = PinnedItemSummary {
            id: "apps.foot".to_owned(),
            label: "Projects".to_owned(),
            original_label: Some("Foot Terminal".to_owned()),
            icon_override: None,
            color_override: Some("gold".to_owned()),
            folder_id: None,
            folder_name: None,
            available: true,
        };
        assert!(matches!(
            pin_glyph_target(&color_only),
            PinGlyphTarget::Icon(spec) if spec.name == IconName::Terminal
        ));

        let missing_glyph = PinnedItemSummary {
            icon_override: Some("missing-glyph-xyz".to_owned()),
            ..color_only.clone()
        };
        assert!(matches!(
            pin_glyph_target(&missing_glyph),
            PinGlyphTarget::Icon(spec) if spec.name == IconName::Terminal
        ));

        let unknown_app = PinnedItemSummary {
            id: "apps.totally-unknown-tool".to_owned(),
            label: "Mystery".to_owned(),
            original_label: Some("Mystery".to_owned()),
            icon_override: Some("missing-glyph-xyz".to_owned()),
            color_override: Some("#12ab34".to_owned()),
            folder_id: None,
            folder_name: None,
            available: true,
        };
        assert!(matches!(
            pin_glyph_target(&unknown_app),
            PinGlyphTarget::Icon(spec) if spec.name == IconName::AppWindow
        ));

        let valid_glyph = PinnedItemSummary {
            icon_override: Some("git-branch".to_owned()),
            ..color_only.clone()
        };
        assert!(matches!(
            pin_glyph_target(&valid_glyph),
            PinGlyphTarget::Icon(spec) if spec.name == IconName::GitBranch
        ));

        let emoji = PinnedItemSummary {
            icon_override: Some("emoji:🚀".to_owned()),
            ..color_only
        };
        assert!(matches!(
            pin_glyph_target(&emoji),
            PinGlyphTarget::Emoji(g) if g == "🚀"
        ));
    }

    #[test]
    fn provider_diagnostics_section_renders_conflicts_and_runtime_errors() {
        let host = InMemorySettingsHost::new();
        let pred = kylver_luau::NormalizedPredicate::prefix("@").expect("valid");
        let mut diag = kylver_services::LauncherProviderDiagnostics::default();
        diag.upsert_conflict(kylver_services::ProviderConflictDiagnostic::new(
            &pred,
            vec!["user.alpha".to_owned(), "user.beta".to_owned()],
            kylver_services::ConflictFallback::BuiltIn {
                provider_id: "kylver.open-windows".to_owned(),
            },
        ));
        diag.record_error("user.broken", "budget exceeded");
        host.set_launcher_provider_diagnostics(diag);

        let state = SettingsState::new(Arc::new(host), SettingsPage::Launcher);
        let mut menu_layer = Vec::new();
        let section = provider_diagnostics_section(&state, &state.look);
        assert!(section.is_some());
        let elems = build(&state, &mut menu_layer);
        assert!(elems.len() >= 2);
    }
}
