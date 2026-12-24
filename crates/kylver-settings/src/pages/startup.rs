// SPDX-License-Identifier: MIT

//! Startup Apps page — manage XDG autostart `.desktop` applications launched at session login.

use kylver_kit::{IconName, KylverLook, resolve_app_icon};
use kylver_services::{AutostartEntry, AutostartSource, DesktopApp, NewAutostartSpec};
use rune::{El, TextEdit, col, el, row, text};

use crate::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, body_font, card_surface, group_card,
    icon_button, keyed_draft_text_field_submit, middle_truncate, mono_font, option_row,
    panel_border, readable_accent_ink, row_desc_font, row_title_font, section_heading,
    small_medium_font, switch_control, switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

mod picker;
pub use picker::{StartupAppPickerState, app_matches_query};

/// Searchable keywords for global settings search across the Startup Apps page.
pub const SEARCH_KEYWORDS: &str = "startup autostart login xdg applications apps desktop session launch add terminal user system overridden";

const TOOLBAR_META: SearchMeta = SearchMeta::new(
    "startup-toolbar",
    "Session Login Autostart",
    "Manage XDG autostart .desktop applications launched when you sign in.",
    "startup autostart login xdg applications apps desktop session launch terminal user system overridden",
);
const ADD_FORM_METAS: [SearchMeta; 5] = [
    SearchMeta::new(
        "startup-pick-installed-app",
        "Installed application",
        "Prefill name, command, and description from an installed .desktop application.",
        "startup autostart app picker desktop",
    ),
    SearchMeta::new(
        "startup-add-name",
        "Name",
        "Display name written to Name= in the autostart .desktop file.",
        "startup autostart add application name",
    ),
    SearchMeta::new(
        "startup-add-exec",
        "Command",
        "Executable path and arguments written to Exec=.",
        "startup autostart add launch command exec",
    ),
    SearchMeta::new(
        "startup-add-comment",
        "Comment",
        "Optional description written to Comment=.",
        "startup autostart add comment description",
    ),
    SearchMeta::new(
        "startup-add-terminal",
        "Run in terminal",
        "Set Terminal=true so the command launches inside your terminal emulator.",
        "startup autostart add terminal",
    ),
];

const DRAFT_KEY_NAME: &str = "startup-name";
const DRAFT_KEY_EXEC: &str = "startup-exec";
const DRAFT_KEY_COMMENT: &str = "startup-comment";

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

fn toolbar_toggle_label(state: &SettingsState) -> &'static str {
    if state.startup_add_open {
        "Close Form"
    } else {
        "+ Add Startup App"
    }
}

fn toolbar_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    TOOLBAR_META.matches_with(query, &[toolbar_toggle_label(state)])
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() || toolbar_matches(state, query) {
        return true;
    }
    if state.startup_add_open && ADD_FORM_METAS.iter().any(|meta| meta.matches(query)) {
        return true;
    }
    state
        .autostart_entries
        .iter()
        .any(|entry| entry_matches_query(entry, query))
}

fn entry_matches_query(entry: &AutostartEntry, query: &SearchQuery) -> bool {
    query.matches_fields(&[
        &entry.name,
        &entry.exec,
        &entry.comment,
        &entry.id,
        source_pill_label(entry.source),
    ])
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);
    if !matches_query(state, &query) {
        return Vec::new();
    }

    let mut out = Vec::new();
    out.push(header_toolbar_row(state, look));

    let mut first_section = true;
    if state.startup_add_open
        && let Some(add_card) = add_startup_app_card(state, look, menu_layer)
    {
        out.push(
            section_heading(look, "ADD STARTUP APPLICATION", first_section)
                .key("startup-add-heading"),
        );
        first_section = false;
        out.push(add_card.key("startup-add-card"));
    }

    if let Some(entries_card) = autostart_entries_card(state, look, &query) {
        out.push(
            section_heading(look, "AUTOSTART APPLICATIONS", first_section)
                .key("startup-entries-heading"),
        );
        out.push(entries_card.key("startup-entries-card"));
    }

    out
}

/// Returns the human-readable source pill label for an [`AutostartSource`].
#[must_use]
pub const fn source_pill_label(source: AutostartSource) -> &'static str {
    match source {
        AutostartSource::User => "User",
        AutostartSource::System => "System",
        AutostartSource::SystemOverridden => "Overridden",
    }
}

/// Resolves a Lucide [`IconName`] for an [`AutostartEntry`].
#[must_use]
pub fn resolve_startup_icon(entry: &AutostartEntry) -> IconName {
    if entry.terminal {
        return IconName::Terminal;
    }
    let spec = resolve_app_icon(&entry.id, &entry.icon, &entry.name, false, false, false);
    if spec.name == IconName::AppWindow && entry.source == AutostartSource::System {
        IconName::Settings
    } else {
        spec.name
    }
}

/// Applies an installed [`DesktopApp`] selection into the Startup Apps inline creation draft
/// fields.
pub fn apply_installed_app_to_draft(state: &mut SettingsState, app: &DesktopApp) {
    let name = app.name.trim().to_owned();
    let exec = app.exec.trim().to_owned();
    let comment = app.description().trim().to_owned();

    state.startup_draft_name.clone_from(&name);
    state.startup_draft_exec.clone_from(&exec);
    state.startup_draft_comment.clone_from(&comment);
    state.startup_draft_terminal = app.terminal;

    state
        .draft_edits
        .insert(DRAFT_KEY_NAME.to_owned(), TextEdit::new(name));
    state
        .draft_edits
        .insert(DRAFT_KEY_EXEC.to_owned(), TextEdit::new(exec));
    state
        .draft_edits
        .insert(DRAFT_KEY_COMMENT.to_owned(), TextEdit::new(comment));
}

/// Reads the current inline creation form draft from `state` and submits a new user autostart
/// entry via [`SettingsState::create_autostart`].
pub fn submit_startup_add_form(state: &mut SettingsState) -> bool {
    let name = draft_text(state, DRAFT_KEY_NAME, &state.startup_draft_name)
        .trim()
        .to_owned();
    let exec = draft_text(state, DRAFT_KEY_EXEC, &state.startup_draft_exec)
        .trim()
        .to_owned();
    let comment = draft_text(state, DRAFT_KEY_COMMENT, &state.startup_draft_comment)
        .trim()
        .to_owned();

    let spec = NewAutostartSpec {
        name,
        exec,
        comment,
        icon: String::new(),
        terminal: state.startup_draft_terminal,
    };
    state.create_autostart(&spec)
}

fn draft_text<'a>(state: &'a SettingsState, key: &str, fallback: &'a str) -> &'a str {
    state
        .draft_edits
        .get(key)
        .map_or(fallback, |edit| edit.text.as_str())
}

fn header_toolbar_row(state: &SettingsState, look: &KylverLook) -> El {
    let c = &look.kit.c;
    let total = state.autostart_entries.len();
    let enabled = state.autostart_entries.iter().filter(|e| e.enabled).count();
    let summary = if total == 0 {
        "No startup apps".to_owned()
    } else {
        format!("{enabled}/{total} enabled")
    };

    let add_btn = action_button(
        look,
        "startup-add-toggle".to_owned(),
        toolbar_toggle_label(state),
        Some(if state.startup_add_open {
            IconName::Close
        } else {
            IconName::Plus
        }),
        !state.startup_add_open,
        false,
        |s, _| {
            if s.startup_add_open {
                s.cancel_startup_add_form();
            } else {
                s.open_startup_add_form();
            }
        },
    );

    let controls = row()
        .gap(8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(badge_pill(look, summary, BadgeTone::Accent))
        .child(add_btn);

    row()
        .key("startup-toolbar")
        .w_full()
        .min_w(0.0)
        .pb(8.0)
        .flex_wrap()
        .gaps(8.0, 10.0)
        .items_center()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(250.0)
                .gap(2.0)
                .child(
                    text("Session Login Autostart")
                        .font(row_title_font(look))
                        .color(c.text_base),
                )
                .child(
                    text("Manage XDG autostart .desktop applications launched when you sign in.")
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
        .child(controls)
}

fn add_startup_app_card(
    state: &SettingsState,
    look: &KylverLook,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows: Vec<Option<El>> = Vec::new();

    if !state.startup_app_picker.apps.is_empty() {
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "startup-pick-installed-app",
                "Installed application",
                "Prefill name, command, and description from an installed .desktop application.",
            ),
            picker::build(state, look, menu_layer),
        )));
    }
    rows.extend(startup_fields(state, look).map(Some));
    rows.push(Some(switch_row(
        look,
        RowSpec::new(
            "startup-add-terminal",
            "Run in terminal",
            "Set Terminal=true so the command launches inside your terminal emulator.",
        ),
        state.startup_draft_terminal,
        |s, on, _| {
            s.startup_draft_terminal = on;
        },
    )));
    rows.push(Some(startup_form_actions(state, look)));
    group_card(look, rows)
}

fn startup_fields(state: &SettingsState, look: &KylverLook) -> [El; 3] {
    let field = |key: &str, label: &str, placeholder: &str| {
        keyed_draft_text_field_submit(
            state,
            look,
            key.to_owned(),
            label.to_owned(),
            placeholder.to_owned(),
            260.0,
            |s, _, _| {
                let _ = submit_startup_add_form(s);
            },
        )
    };
    [
        option_row(
            look,
            RowSpec::new(
                "startup-add-name",
                "Name",
                "Display name written to Name= in the autostart .desktop file.",
            ),
            field(DRAFT_KEY_NAME, "Application name", "e.g. Syncthing"),
        ),
        option_row(
            look,
            RowSpec::new(
                "startup-add-exec",
                "Command",
                "Executable path and arguments written to Exec=.",
            ),
            field(
                DRAFT_KEY_EXEC,
                "Launch command",
                "e.g. syncthing serve --no-browser",
            ),
        ),
        option_row(
            look,
            RowSpec::new(
                "startup-add-comment",
                "Comment",
                "Optional description written to Comment=.",
            ),
            field(
                DRAFT_KEY_COMMENT,
                "Comment (optional)",
                "Optional short description",
            ),
        ),
    ]
}

fn startup_form_actions(state: &SettingsState, look: &KylverLook) -> El {
    let has_name = !draft_text(state, DRAFT_KEY_NAME, &state.startup_draft_name)
        .trim()
        .is_empty();
    let has_exec = !draft_text(state, DRAFT_KEY_EXEC, &state.startup_draft_exec)
        .trim()
        .is_empty();
    let can_submit = has_name && has_exec;

    let cancel_btn = action_button(
        look,
        "startup-add-cancel".to_owned(),
        "Cancel",
        None,
        false,
        false,
        |s, _| s.cancel_startup_add_form(),
    );
    let submit_btn = action_button(
        look,
        "startup-add-submit".to_owned(),
        "Add",
        Some(IconName::Check),
        true,
        !can_submit,
        |s, _| {
            let _ = submit_startup_add_form(s);
        },
    );

    row()
        .key("startup-add-actions")
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(8.0)
        .justify_end()
        .items_center()
        .child(cancel_btn)
        .child(submit_btn)
}

fn autostart_entries_card(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let c = &look.kit.c;
    let generic_match = toolbar_matches(state, query);
    let add_form_match =
        state.startup_add_open && ADD_FORM_METAS.iter().any(|meta| meta.matches(query));
    let matching: Vec<&AutostartEntry> = state
        .autostart_entries
        .iter()
        .filter(|entry| generic_match || entry_matches_query(entry, query))
        .collect();

    if matching.is_empty() {
        if add_form_match {
            return None;
        }
        let empty_msg = if state.autostart_entries.is_empty() {
            "No startup applications configured yet. Click \"+ Add Startup App\" to launch an app when you sign in."
        } else {
            "No startup applications match your search."
        };
        return group_card(
            look,
            vec![Some(
                row()
                    .key("startup-empty-state")
                    .w_full()
                    .px(18.0)
                    .py(16.0)
                    .gap(10.0)
                    .items_center()
                    .child(look.icon_el(IconName::Rocket, 16.0, c.text_muted))
                    .child(
                        text(empty_msg)
                            .font(row_desc_font(look))
                            .color(c.text_muted)
                            .wrap()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            )],
        );
    }

    let rows: Vec<Option<El>> = matching
        .into_iter()
        .map(|entry| Some(autostart_entry_row(look, entry)))
        .collect();

    group_card(look, rows)
}

fn autostart_entry_row(look: &KylverLook, entry: &AutostartEntry) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let icon = resolve_startup_icon(entry);
    let icon_color = if entry.enabled {
        c.icon_accent
    } else {
        c.text_muted
    };

    let exec_display = middle_truncate(&entry.exec, 48);

    let mut meta_col = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(
        text(entry.name.clone())
            .key(format!("startup-entry-{}-name", entry.id))
            .font(body_font(look))
            .color(c.text_base)
            .truncate(),
    );

    if !entry.comment.trim().is_empty() {
        meta_col = meta_col.child(
            text(entry.comment.clone())
                .key(format!("startup-entry-{}-comment", entry.id))
                .font(row_desc_font(look))
                .color(c.text_muted)
                .truncate(),
        );
    }

    meta_col = meta_col.child(
        text(exec_display)
            .key(format!("startup-entry-{}-exec", entry.id))
            .font(mono_font(look))
            .color(c.text_muted)
            .truncate(),
    );

    let actions = entry_actions(look, entry);

    let icon_tile = el()
        .size(30.0, 30.0)
        .center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, panel_border(look))
        .child(look.icon_el(icon, 16.0, icon_color))
        .a11y_hidden();

    let header = row()
        .grow(1.0)
        .shrink()
        .min_w(210.0)
        .gap(12.0)
        .items_center()
        .child(icon_tile)
        .child(meta_col);

    row()
        .key(format!("startup-entry-{}", entry.id))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .flex_wrap()
        .gaps(8.0, 12.0)
        .items_center()
        .child(header)
        .child(actions)
}

fn entry_actions(look: &KylverLook, entry: &AutostartEntry) -> El {
    let id_toggle = entry.id.clone();
    let source_pill = render_source_pill(look, &entry.id, entry.source);

    let toggle = switch_control(
        look,
        format!("startup-entry-{}-toggle", entry.id),
        &format!("Toggle {}", entry.name),
        entry.enabled,
        false,
        move |s, on, _| s.set_autostart_enabled(&id_toggle, on),
    );

    let mut actions = row()
        .gap(10.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(source_pill)
        .child(toggle);

    if entry.source == AutostartSource::User {
        let id_delete = entry.id.clone();
        actions = actions.child(icon_button(
            look,
            format!("startup-entry-{}-delete", entry.id),
            format!("Delete {}", entry.name),
            IconName::Trash,
            false,
            move |s, _| s.remove_autostart(&id_delete),
        ));
    }

    actions
}

fn render_source_pill(look: &KylverLook, entry_id: &str, source: AutostartSource) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, preferred) = match source {
        AutostartSource::User => (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            c.text_accent,
        ),
        AutostartSource::System => (look.fill.muted, panel_border(look), c.text_muted),
        AutostartSource::SystemOverridden => (c.warning.bg, c.warning.border, c.warning.fg),
    };
    let ink = readable_accent_ink(look, card_surface(look), fill, preferred);

    row()
        .key(format!("startup-entry-{entry_id}-source"))
        .px(8.0)
        .py(2.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(
            text(source_pill_label(source))
                .font(small_medium_font(look))
                .color(ink),
        )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_services::{AppBadge, AutostartSource, DesktopApp};
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::{SettingsPage, SettingsState};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    #[test]
    fn source_labels_and_user_system_overridden_mutations() {
        assert_eq!(source_pill_label(AutostartSource::User), "User");
        assert_eq!(source_pill_label(AutostartSource::System), "System");
        assert_eq!(
            source_pill_label(AutostartSource::SystemOverridden),
            "Overridden"
        );

        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Startup);
        assert_initial_sources(&state);
        check_system_override(&mut state);
        check_user_app_lifecycle(&mut state);
    }

    fn assert_initial_sources(state: &SettingsState) {
        // Fixture has System (`polkit-agent`), SystemOverridden (`nm-applet`), and User (`syncthing`).
        assert_eq!(state.autostart_entries.len(), 3);
        assert!(
            state
                .autostart_entries
                .iter()
                .any(|e| e.source == AutostartSource::System)
        );
        assert!(
            state
                .autostart_entries
                .iter()
                .any(|e| e.source == AutostartSource::SystemOverridden)
        );
        assert!(
            state
                .autostart_entries
                .iter()
                .any(|e| e.source == AutostartSource::User)
        );
    }

    fn check_system_override(state: &mut SettingsState) {
        // Disable System entry -> transitions to SystemOverridden (`enabled == false`).
        state.set_autostart_enabled("polkit-agent", false);
        let polkit = state
            .autostart_entries
            .iter()
            .find(|e| e.id == "polkit-agent")
            .expect("polkit-agent");
        assert!(!polkit.enabled);
        assert_eq!(polkit.source, AutostartSource::SystemOverridden);

        // Re-enable transitions back to System (`enabled == true`).
        state.set_autostart_enabled("polkit-agent", true);
        let polkit = state
            .autostart_entries
            .iter()
            .find(|e| e.id == "polkit-agent")
            .expect("polkit-agent");
        assert!(polkit.enabled);
        assert_eq!(polkit.source, AutostartSource::System);
    }

    fn check_user_app_lifecycle(state: &mut SettingsState) {
        // Open inline add form, apply an installed desktop app, and submit.
        state.open_startup_add_form();
        assert!(state.startup_add_open);
        let sample_app = DesktopApp {
            id: "apps.foot".to_owned(),
            desktop_id: "foot".to_owned(),
            name: "Foot Terminal".to_owned(),
            generic_name: "Wayland terminal emulator".to_owned(),
            comment: "Fast Wayland terminal".to_owned(),
            exec: "foot".to_owned(),
            raw_exec: "foot".to_owned(),
            icon_name: "foot".to_owned(),
            icon_path: None,
            keywords: Vec::new(),
            categories: Vec::new(),
            terminal: false,
            startup_wm_class: None,
            badge: AppBadge::None,
            desktop_file: PathBuf::from("/usr/share/applications/foot.desktop"),
        };
        apply_installed_app_to_draft(state, &sample_app);
        assert_eq!(
            state
                .draft_edits
                .get(DRAFT_KEY_NAME)
                .map(|e| e.text.as_str()),
            Some("Foot Terminal")
        );
        assert!(submit_startup_add_form(state));
        assert!(!state.startup_add_open);
        let created = state
            .autostart_entries
            .iter()
            .find(|e| e.name == "Foot Terminal")
            .cloned()
            .expect("Foot Terminal created");
        assert_eq!(created.source, AutostartSource::User);

        // Delete User entry succeeds.
        state.remove_autostart(&created.id);
        assert!(!state.autostart_entries.iter().any(|e| e.id == created.id));
    }

    #[test]
    fn search_filtering_and_empty_state_render_cleanly() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Startup);

        for word in SEARCH_KEYWORDS.split_whitespace() {
            assert!(
                matches_search(&state, word),
                "Startup Apps must match keyword `{word}`"
            );
            state.search_query.replace_text(word.to_owned());
            let mut menu_layer = Vec::new();
            assert!(
                !build(&state, &mut menu_layer).is_empty(),
                "Startup Apps build() must render for keyword `{word}`"
            );
        }

        // Dynamic entry name and exec match.
        assert!(matches_search(&state, "syncthing"));
        assert!(matches_search(&state, "nm-applet"));
        assert!(!matches_search(&state, "zzzz-missing-app-999"));

        // Empty autostart list renders clean empty state without panicking.
        state.search_query.clear();
        state.autostart_entries.clear();
        let mut menu_layer = Vec::new();
        let els = build(&state, &mut menu_layer);
        assert!(els.len() >= 3);
    }

    #[test]
    fn headless_cpu_panel_runtime_renders_startup_page_closed_open_and_empty() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::Startup);

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for Startup");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        // 1. Default populated list.
        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step initial Startup frame")
            .expect("Startup frame commit");
        assert!(commit.instance_count > 10);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);

        // 2. Expanded inline add form.
        let _ = rt.update_state(|s, _| {
            s.open_startup_add_form();
            true
        });
        let open_commit = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step Startup frame with add form")
            .expect("Startup add form commit");
        assert!(open_commit.instance_count > commit.instance_count);
        rt.on_frame_done(open_commit.slot_idx, open_commit.frame_seq);

        // 3. Empty state renders cleanly.
        let _ = rt.update_state(|s, _| {
            s.cancel_startup_add_form();
            s.autostart_entries.clear();
            true
        });
        let empty_commit = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step Startup empty-state frame")
            .expect("Startup empty-state commit");
        assert!(empty_commit.instance_count > 10);
        rt.on_frame_done(empty_commit.slot_idx, empty_commit.frame_seq);
    }
}
