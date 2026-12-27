// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::Arc;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{AppBadge, AutostartSource, DesktopApp, ServicePaths};
use kylver_shell_core::CpuPanelRuntime;
use rune::FontSmoothing;

use super::*;
use crate::host::{InMemorySettingsHost, KylverSettingsHost, LiveSettingsHost};
use crate::state::{SettingsPage, SettingsState};
use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

#[test]
fn source_labels_and_user_system_overridden_mutations() {
    assert_eq!(
        (
            source_pill_label(AutostartSource::User),
            source_pill_label(AutostartSource::System),
            source_pill_label(AutostartSource::SystemOverridden),
        ),
        ("User", "System", "Overridden")
    );

    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Startup);
    assert_initial_sources(&state);
    check_system_override(&mut state);
    check_user_app_lifecycle(&mut state);
}

fn assert_initial_sources(state: &SettingsState) {
    assert_eq!(state.autostart_entries.len(), 3);
    let has_source = |src| state.autostart_entries.iter().any(|e| e.source == src);
    assert!(
        has_source(AutostartSource::System)
            && has_source(AutostartSource::SystemOverridden)
            && has_source(AutostartSource::User)
    );
}

fn check_system_override(state: &mut SettingsState) {
    state.set_autostart_enabled("polkit-agent", false);
    let polkit = state
        .autostart_entries
        .iter()
        .find(|e| e.id == "polkit-agent")
        .expect("polkit-agent");
    assert_eq!(
        (polkit.enabled, polkit.source),
        (false, AutostartSource::SystemOverridden)
    );

    state.set_autostart_enabled("polkit-agent", true);
    let polkit = state
        .autostart_entries
        .iter()
        .find(|e| e.id == "polkit-agent")
        .expect("polkit-agent");
    assert_eq!(
        (polkit.enabled, polkit.source),
        (true, AutostartSource::System)
    );
}

fn check_user_app_lifecycle(state: &mut SettingsState) {
    state.open_startup_add_form();
    assert!(state.startup.add_open);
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
        prefers_non_default_gpu: false,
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
    assert!(!state.startup.add_open);
    let created = state
        .autostart_entries
        .iter()
        .find(|e| e.name == "Foot Terminal")
        .cloned()
        .expect("Foot Terminal created");
    assert_eq!(created.source, AutostartSource::User);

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

    assert!(matches_search(&state, "syncthing"));
    assert!(matches_search(&state, "nm-applet"));
    assert!(!matches_search(&state, "zzzz-missing-app-999"));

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

    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
        .expect("create CpuPanelRuntime for Startup");
    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

    let commit = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("step initial Startup frame")
        .expect("Startup frame commit");
    assert!(commit.instance_count > 10);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);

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

fn seed_work_calendar_draft(state: &mut SettingsState) {
    state.open_startup_add_form();
    state
        .draft_edits
        .insert(DRAFT_KEY_NAME.to_owned(), TextEdit::new("Work calendar"));
    state.draft_edits.insert(
        DRAFT_KEY_EXEC.to_owned(),
        TextEdit::new("work-calendar --minimized"),
    );
    state
        .draft_edits
        .insert(DRAFT_KEY_COMMENT.to_owned(), TextEdit::new("Team schedule"));
    state.startup.draft_terminal = true;
}

fn assert_work_calendar_draft(state: &SettingsState) {
    assert_eq!(
        (
            draft_text(state, DRAFT_KEY_NAME, &state.startup.draft_name),
            draft_text(state, DRAFT_KEY_EXEC, &state.startup.draft_exec),
            draft_text(state, DRAFT_KEY_COMMENT, &state.startup.draft_comment),
            state.startup.draft_terminal,
        ),
        (
            "Work calendar",
            "work-calendar --minimized",
            "Team schedule",
            true,
        )
    );
}

#[test]
fn draft_persists_across_reselect_navigation_search_and_hide_until_discard_or_add() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Startup);

    seed_work_calendar_draft(&mut state);
    state.navigate_to(SettingsPage::Startup);
    assert!(state.startup.add_open);
    assert_work_calendar_draft(&state);

    state.navigate_to(SettingsPage::Appearance);
    state.navigate_to(SettingsPage::Startup);
    assert!(state.startup.add_open);
    assert_work_calendar_draft(&state);

    state.search_query.replace_text("bluetooth");
    assert!(!matches_search(&state, "bluetooth"));
    state.search_query.clear();
    assert!(state.startup.add_open);
    assert_work_calendar_draft(&state);

    state.clear_cached_editors();
    assert_work_calendar_draft(&state);

    state.hide_startup_add_form();
    assert_eq!(
        (
            state.startup.add_open,
            state.has_startup_draft(),
            toolbar_toggle_label(&state)
        ),
        (false, true, "Resume Draft")
    );
    state.open_startup_add_form();
    assert!(state.startup.add_open);
    assert_work_calendar_draft(&state);

    state.cancel_startup_add_form();
    assert_eq!(
        (
            state.startup.add_open,
            state.startup.add_mode,
            state.has_startup_draft(),
            toolbar_toggle_label(&state),
            state.draft_edits.contains_key(DRAFT_KEY_NAME),
            state.startup.draft_terminal,
        ),
        (
            false,
            StartupAddMode::ManualCommand,
            false,
            "Add Startup App",
            false,
            false,
        )
    );

    seed_work_calendar_draft(&mut state);
    assert!(submit_startup_add_form(&mut state));
    assert_eq!(
        (state.startup.add_open, state.has_startup_draft()),
        (false, false)
    );
    assert!(
        state
            .autostart_entries
            .iter()
            .any(|e| e.name == "Work calendar" && e.terminal)
    );
}

#[test]
fn remove_confirmation_protects_system_and_keeps_disable_distinct() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Startup);

    state.arm_startup_remove("polkit-agent");
    assert!(state.startup.remove_confirm_id.is_none());
    state.arm_startup_remove("nm-applet");
    assert!(state.startup.remove_confirm_id.is_none());

    state.remove_autostart("polkit-agent");
    assert!(state.save_error.is_some());
    assert!(
        state
            .autostart_entries
            .iter()
            .any(|e| e.id == "polkit-agent")
    );

    state.set_autostart_enabled("syncthing", false);
    let syncthing = state
        .autostart_entries
        .iter()
        .find(|e| e.id == "syncthing")
        .expect("syncthing still present after disable");
    assert_eq!(
        (syncthing.enabled, syncthing.source),
        (false, AutostartSource::User)
    );

    state.arm_startup_remove("syncthing");
    assert_eq!(
        state.startup.remove_confirm_id.as_deref(),
        Some("syncthing")
    );
    state.navigate_to(SettingsPage::Startup);
    assert_eq!(
        state.startup.remove_confirm_id.as_deref(),
        Some("syncthing")
    );
    state.confirm_startup_remove("polkit-agent");
    assert_eq!(state.autostart_entries.len(), 3);

    state.cancel_startup_remove();
    assert_eq!(
        (
            state.startup.remove_confirm_id.as_deref(),
            state.autostart_entries.len()
        ),
        (None, 3)
    );

    state.arm_startup_remove("syncthing");
    state.navigate_to(SettingsPage::Appearance);
    assert!(state.startup.remove_confirm_id.is_none());
    state.navigate_to(SettingsPage::Startup);

    state.arm_startup_remove("syncthing");
    state.confirm_startup_remove("syncthing");
    assert_eq!(
        (
            state.startup.remove_confirm_id.as_deref(),
            state.autostart_entries.len(),
            state.visible_status_banner(),
        ),
        (None, 2, Some("Removed startup app `Syncthing`"))
    );
}

#[test]
fn refresh_clears_stale_remove_confirmation() {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = host.clone();
    let mut state = SettingsState::new(trait_host, SettingsPage::Startup);

    state.arm_startup_remove("syncthing");
    assert_eq!(
        state.startup.remove_confirm_id.as_deref(),
        Some("syncthing")
    );
    host.remove_autostart("syncthing")
        .expect("external removal");
    state.refresh_autostart();
    assert!(state.startup.remove_confirm_id.is_none());
}

#[test]
fn isolated_live_host_create_cancel_remove_and_protect_system() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut paths = ServicePaths::in_dir(tmp.path());
    let user_dir = tmp.path().join("autostart");
    let system_root = tmp.path().join("sys");
    let system_dir = system_root.join("autostart");
    std::fs::create_dir_all(&user_dir).expect("create user autostart dir");
    std::fs::create_dir_all(&system_dir).expect("create system autostart dir");
    paths.system_shell_configs = vec![system_root.join("shell.toml")];

    let sys_file = system_dir.join("sys-helper.desktop");
    std::fs::write(
        &sys_file,
        "[Desktop Entry]\nType=Application\nName=System Helper\nExec=/usr/bin/sys-helper\n",
    )
    .expect("write system desktop file");

    let live =
        LiveSettingsHost::with_service_paths(paths, None, tmp.path().join("kylver.sock"), None);
    let host: Arc<dyn KylverSettingsHost> = Arc::new(live);
    let mut state = SettingsState::new(host, SettingsPage::Startup);

    seed_work_calendar_draft(&mut state);
    assert!(submit_startup_add_form(&mut state));
    let created = state
        .autostart_entries
        .iter()
        .find(|e| e.name == "Work calendar")
        .cloned()
        .expect("created Work calendar");
    assert_eq!(
        (
            created.source,
            created.terminal,
            created.desktop_path.exists()
        ),
        (AutostartSource::User, true, true)
    );

    state.arm_startup_remove("sys-helper");
    assert!(state.startup.remove_confirm_id.is_none());
    state.remove_autostart("sys-helper");
    assert!(state.save_error.is_some() && sys_file.exists());

    state.arm_startup_remove(&created.id);
    state.cancel_startup_remove();
    assert!(created.desktop_path.exists());

    state.arm_startup_remove(&created.id);
    state.confirm_startup_remove(&created.id);
    assert!(!created.desktop_path.exists() && sys_file.exists());
}

#[test]
fn cleared_installed_app_draft_does_not_resurrect_after_clear_cached_editors() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Startup);

    let app = DesktopApp {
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
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: AppBadge::None,
        desktop_file: PathBuf::from("/usr/share/applications/foot.desktop"),
    };
    state.open_startup_add_form();
    apply_installed_app_to_draft(&mut state, &app);

    state
        .draft_edits
        .insert(DRAFT_KEY_NAME.to_owned(), TextEdit::new(""));
    state
        .draft_edits
        .insert(DRAFT_KEY_EXEC.to_owned(), TextEdit::new(""));
    state
        .draft_edits
        .insert(DRAFT_KEY_COMMENT.to_owned(), TextEdit::new(""));
    assert!(!state.has_startup_draft());

    state.clear_cached_editors();
    assert!(!state.has_startup_draft());
    assert_eq!(
        (
            draft_text(&state, DRAFT_KEY_NAME, &state.startup.draft_name),
            draft_text(&state, DRAFT_KEY_EXEC, &state.startup.draft_exec),
            draft_text(&state, DRAFT_KEY_COMMENT, &state.startup.draft_comment),
            state.startup.draft_terminal,
        ),
        ("", "", "", false)
    );
    state.hide_startup_add_form();
    assert_eq!(toolbar_toggle_label(&state), "Add Startup App");
}

#[test]
fn clear_cached_editors_keeps_focused_empty_startup_edit_and_clears_fallbacks() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Startup);

    state.startup.draft_name = "Foot Terminal".to_owned();
    state.startup.draft_exec = "foot".to_owned();
    state.startup.draft_comment = "Fast terminal".to_owned();
    let mut focused_name = TextEdit::new("");
    focused_name.focused = true;
    state
        .draft_edits
        .insert(DRAFT_KEY_NAME.to_owned(), focused_name);
    state
        .draft_edits
        .insert(DRAFT_KEY_EXEC.to_owned(), TextEdit::new(""));
    state
        .draft_edits
        .insert(DRAFT_KEY_COMMENT.to_owned(), TextEdit::new(""));

    state.clear_cached_editors();
    assert!(state.draft_edits.contains_key(DRAFT_KEY_NAME));
    assert!(!state.draft_edits.contains_key(DRAFT_KEY_EXEC));
    assert!(!state.draft_edits.contains_key(DRAFT_KEY_COMMENT));
    assert!(!state.has_startup_draft());
    assert_eq!(
        (
            draft_text(&state, DRAFT_KEY_NAME, &state.startup.draft_name),
            draft_text(&state, DRAFT_KEY_EXEC, &state.startup.draft_exec),
            draft_text(&state, DRAFT_KEY_COMMENT, &state.startup.draft_comment),
        ),
        ("", "", "")
    );
}
