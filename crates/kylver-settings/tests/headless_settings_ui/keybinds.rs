// SPDX-License-Identifier: MIT

use super::*;
use kylver_luau::{
    DEFAULT_RESIZE_STEP_PX, KeybindCategory, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX,
};
use kylver_settings::{key_event_to_chord, reconcile_post_frame_recording};

#[test]
fn keybinds_page_recording_conflicts_resize_step_reset_and_luau_handoff() {
    let (host, mut rt) = open_page(SettingsPage::Keybinds);

    // All 3 keybind categories are populated.
    let categories_present = rt.inspect_state(|s| {
        KeybindCategory::ALL
            .iter()
            .all(|cat| s.keybinds.iter().any(|kb| kb.category == *cat))
    });
    assert!(
        categories_present,
        "all 3 keybind categories must be present"
    );

    // Helper chord conversion sanity checks.
    let mod_d = logo_key(Key::Text("d".to_owned()));
    assert_eq!(key_event_to_chord(&mod_d).as_deref(), Some("Mod+D"));
    let lock_only = KeyEvent {
        key: Key::CapsLock,
        mods: Mods::default(),
    };
    assert_eq!(key_event_to_chord(&lock_only), None);

    cancel_launcher_recording(&mut rt);
    wait_for_chord(&mut rt, &lock_only);
    commit_launcher_chord(&mut rt, &mod_d);
    record_terminal_conflict(&mut rt);
    reset_launcher_chord(&mut rt);
    clamp_resize_step_and_reset_all(&mut rt);
    edit_keybind_workflow(&mut rt, &host);
}

fn logo_key(key: Key) -> KeyEvent {
    KeyEvent {
        key,
        mods: Mods {
            logo: true,
            ..Mods::default()
        },
    }
}

fn cancel_launcher_recording(rt: &mut Panel) {
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("launcher_toggle");
        assert_eq!(state.recording_keybind.as_deref(), Some("launcher_toggle"));
        let consumed = state.handle_key(&KeyEvent::from(Key::Escape), tx);
        assert!(consumed);
        true
    });
    assert!(rt.inspect_state(|s| s.recording_keybind.is_none()));
    assert!(
        !rt.inspect_state(|s| s.should_close),
        "Escape during keybind recording must NOT close the Settings window"
    );
}

fn wait_for_chord(rt: &mut Panel, lock_only: &KeyEvent) {
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("launcher_toggle");
        let consumed = state.handle_key(lock_only, tx);
        assert!(consumed);
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        Some("launcher_toggle".to_owned())
    );

    // Render while recording to ensure "Press keys..." state renders cleanly.
    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame while recording")
        .expect("recording frame commit");
    assert!(commit.instance_count > 10);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
}

fn keybind<'a>(state: &'a SettingsState, id: &str) -> &'a kylver_settings::KeybindEntry {
    state
        .keybinds
        .iter()
        .find(|kb| kb.id == id)
        .unwrap_or_else(|| panic!("missing keybind {id}"))
}

fn commit_launcher_chord(rt: &mut Panel, mod_d: &KeyEvent) {
    let _ = rt.update_state(|state, tx| {
        assert!(state.handle_key(mod_d, tx));
        true
    });
    assert!(rt.inspect_state(|s| s.recording_keybind.is_none()));
    rt.inspect_state(|s| {
        let launcher = keybind(s, "launcher_toggle");
        assert_eq!(launcher.current_chord, "Mod+D");
        assert!(launcher.overridden);
        assert!(launcher.conflict_with.is_empty());
    });
}

fn record_terminal_conflict(rt: &mut Panel) {
    let mod_enter = logo_key(Key::Enter);
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("launcher_toggle");
        assert!(state.handle_key(&mod_enter, tx));
        true
    });
    rt.inspect_state(|s| {
        let launcher = keybind(s, "launcher_toggle");
        let terminal = keybind(s, "terminal_open");
        assert_eq!(launcher.conflict_with, vec!["terminal_open"]);
        assert_eq!(terminal.conflict_with, vec!["launcher_toggle"]);
        let banner = &s.status_banner;
        assert!(
            banner
                .as_deref()
                .is_some_and(|b| b.contains("conflicts with")),
            "conflict banner must explain colliding action, got {banner:?}"
        );
    });

    // Render with conflict badges active.
    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame with conflicts")
        .expect("conflict frame commit");
    assert!(commit.instance_count > 10);
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
}

fn reset_launcher_chord(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.reset_keybind("launcher_toggle");
        true
    });
    rt.inspect_state(|s| {
        let launcher = keybind(s, "launcher_toggle");
        assert_eq!(launcher.current_chord, "Mod+Space");
        assert!(!launcher.overridden);
        assert_eq!(
            launcher.conflict_with,
            vec![kylver_settings::shortcut_conflicts::LAYOUT_SWITCH_CONFLICT_ID]
        );
    });
}

fn clamp_resize_step_and_reset_all(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.set_keybind("window_close", "Mod+Q");
        state.set_resize_step_px(500);
        assert_eq!(state.resize_step_px, MAX_RESIZE_STEP_PX);
        state.set_resize_step_px(4);
        assert_eq!(state.resize_step_px, MIN_RESIZE_STEP_PX);
        state.set_resize_step_px(96);
        assert_eq!(state.resize_step_px, 96);
        state.reset_all_keybinds();
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.resize_step_px),
        DEFAULT_RESIZE_STEP_PX
    );
    assert!(rt.inspect_state(|s| s.keybinds.iter().all(|kb| !kb.overridden)));
}

fn edit_keybind_workflow(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        let wf = state
            .luau_configs
            .iter()
            .find(|c| c.id == "kylver.keybinds")
            .expect("kylver.keybinds luau config")
            .target
            .clone();
        state.open_in_editor(&wf);
        state.reload_workflows();
        true
    });
    assert_eq!(host.workflow_reloads(), 1);
    assert!(matches!(
        host.recorded_editor_opens().last(),
        Some(EditorTarget::BundledPlugin { entry_file, .. }) if entry_file == "keybinds.luau"
    ));
}

#[test]
fn keybind_recording_handles_wayland_ctrl_cmd_modifiers_rejects_bare_text_and_yields_to_text_focus()
{
    let ctrl_d = wayland_ctrl_d();
    check_alt_and_shift_chords();
    check_special_keys();
    let bare_f = rejected_printable_key();

    let (_host, mut rt) = open_page(SettingsPage::Keybinds);
    reject_bare_launcher_key(&mut rt, &bare_f);
    record_wayland_chord(&mut rt, &ctrl_d);
    focus_search_while_recording(&mut rt, &ctrl_d);
}

fn wayland_ctrl_d() -> KeyEvent {
    // Wayland sets `cmd: ctrl` alongside `ctrl: true`; `Ctrl+<key>` must NOT become `Mod+Ctrl+<key>`.
    let ctrl_d = KeyEvent {
        key: Key::Command('d'),
        mods: Mods {
            ctrl: true,
            cmd: true,
            ..Mods::default()
        },
    };
    assert_eq!(key_event_to_chord(&ctrl_d).as_deref(), Some("Ctrl+D"));

    let ctrl_shift_d = KeyEvent {
        key: Key::Command('d'),
        mods: Mods {
            ctrl: true,
            cmd: true,
            shift: true,
            ..Mods::default()
        },
    };
    assert_eq!(
        key_event_to_chord(&ctrl_shift_d).as_deref(),
        Some("Ctrl+Shift+D")
    );

    ctrl_d
}

fn check_alt_and_shift_chords() {
    let alt_d = KeyEvent {
        key: Key::Text("d".to_owned()),
        mods: Mods {
            alt: true,
            ..Mods::default()
        },
    };
    assert_eq!(key_event_to_chord(&alt_d), None);

    let super_shift_1 = KeyEvent {
        key: Key::Text("!".to_owned()),
        mods: Mods {
            logo: true,
            shift: true,
            ..Mods::default()
        },
    };
    assert_eq!(
        key_event_to_chord(&super_shift_1).as_deref(),
        Some("Mod+Shift+1")
    );
}

fn check_special_keys() {
    let cases = [
        (logo_key(Key::Left), "Mod+Left"),
        (KeyEvent::from(Key::Function(5)), "F5"),
        (logo_key(Key::Backspace), "Mod+BackSpace"),
        (KeyEvent::from(Key::PrintScreen), "Print"),
    ];
    for (event, chord) in cases {
        assert_eq!(key_event_to_chord(&event).as_deref(), Some(chord));
    }
}

fn rejected_printable_key() -> KeyEvent {
    // Bare printable characters (even with Shift only) must be rejected.
    let bare_f = KeyEvent::from(Key::Text("f".to_owned()));
    let bare_space = KeyEvent::from(Key::Text(" ".to_owned()));
    let shift_a = KeyEvent {
        key: Key::Text("A".to_owned()),
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    };
    assert_eq!(key_event_to_chord(&bare_f), None);
    assert_eq!(key_event_to_chord(&bare_space), None);
    assert_eq!(key_event_to_chord(&shift_a), None);

    bare_f
}

fn reject_bare_launcher_key(rt: &mut Panel, bare_f: &KeyEvent) {
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("launcher_toggle");
        assert!(state.handle_key(bare_f, tx));
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.as_deref().map(str::to_owned)),
        Some("launcher_toggle".to_owned())
    );
    assert!(rt.inspect_state(|s| {
        s.status_banner
            .as_deref()
            .is_some_and(|b| b.contains("Mod") && b.contains("Ctrl"))
    }));
    assert_eq!(
        rt.inspect_state(|s| keybind(s, "launcher_toggle").current_chord.clone()),
        "Mod+Space"
    );
}

fn record_wayland_chord(rt: &mut Panel, ctrl_d: &KeyEvent) {
    let _ = rt.update_state(|state, tx| {
        assert!(state.handle_key(ctrl_d, tx));
        true
    });
    assert_eq!(
        rt.inspect_state(|s| keybind(s, "launcher_toggle").current_chord.clone()),
        "Ctrl+D"
    );
}

fn focus_search_while_recording(rt: &mut Panel, ctrl_d: &KeyEvent) {
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("window_close");
        state.search_query.focused = true;
        let consumed = state.handle_key(ctrl_d, tx);
        assert!(
            !consumed,
            "focused text input must cancel recording and pass key through"
        );
        assert!(state.recording_keybind.is_none());
        true
    });

    // 4. `poll()` also clears recording if a text input gains focus.
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind("window_close");
        state.search_query.focused = true;
        assert!(state.poll(tx));
        assert!(state.recording_keybind.is_none());
        true
    });
}

#[test]
fn pointer_click_toggles_switches_and_cancels_keybind_recording() {
    let (_host, mut rt) = open_page(SettingsPage::Keybinds);

    step_recording(&mut rt);
    let (first, second) = capture_buttons(&mut rt);
    assert_ne!(first.id, second.id);
    reset_recording(&mut rt);

    first.click(&mut rt);
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        Some(first.id.clone())
    );
    first.click(&mut rt);
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        None,
        "clicking active capture button must toggle recording off"
    );

    first.click(&mut rt);
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        Some(first.id.clone())
    );
    second.click(&mut rt);
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        Some(second.id),
        "clicking a different capture button must switch recording to the new action"
    );

    click_recording(&mut rt, 320.0, 20.0);
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        None,
        "clicking outside any capture button must cancel recording"
    );

    first.click(&mut rt);
    assert!(rt.inspect_state(|s| s.recording_keybind.is_some()));
    press_search_while_recording(&mut rt);
}

fn step_recording(rt: &mut Panel) {
    if let Some(commit) = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame")
    {
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
        let _ = reconcile_post_frame_recording(rt);
    }
}

fn click_recording(rt: &mut Panel, x: f32, y: f32) {
    rt.pointer_move(x, y);
    dispatch_pointer_button(rt, x, y, PointerButton::Primary, true);
    dispatch_pointer_button(rt, x, y, PointerButton::Primary, false);
    step_recording(rt);
}

fn reset_recording(rt: &mut Panel) {
    let _ = rt.update_state(|s, _| {
        s.cancel_recording_keybind();
        true
    });
    step_recording(rt);
}

struct CaptureButton {
    id: String,
    y: f32,
}

impl CaptureButton {
    // Right-hand capture column in the standard 960x720 viewport.
    const X: f32 = 815.0;

    fn click(&self, rt: &mut Panel) {
        click_recording(rt, Self::X, self.y);
    }
}

fn capture_buttons(rt: &mut Panel) -> (CaptureButton, CaptureButton) {
    let mut hits = (90..360).step_by(12).filter_map(|y_step| {
        let y = y_step as f32;
        reset_recording(rt);
        click_recording(rt, CaptureButton::X, y);
        rt.inspect_state(|s| s.recording_keybind.clone())
            .map(|id| CaptureButton { id, y })
    });
    let first = hits.next().expect("must hit first keybind capture button");
    let second = hits
        .find(|hit| hit.id != first.id)
        .expect("must hit second keybind capture button");
    (first, second)
}

fn press_search_while_recording(rt: &mut Panel) {
    rt.pointer_move(125.0, 68.0);
    dispatch_pointer_button(rt, 125.0, 68.0, PointerButton::Primary, true);
    step_recording(rt);
    assert!(
        rt.inspect_state(|s| s.search_query.focused),
        "clicking left-rail search box must focus search_query"
    );
    assert_eq!(
        rt.inspect_state(|s| s.recording_keybind.clone()),
        None,
        "clicking into Search input must cancel active keybind recording"
    );
    dispatch_pointer_button(rt, 125.0, 68.0, PointerButton::Primary, false);
    step_recording(rt);
}

fn rendered_row_texts(rt: &Panel, id: &str) -> Vec<String> {
    let elements = rt.runtime().elements();
    let row_key = format!("settings-row-{id}");
    let row_path = elements
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(row_key.as_str()))
        .map(|e| e.path.clone())
        .unwrap_or_else(|| panic!("missing rendered row {row_key}"));
    let prefix = format!("{row_path}/");
    elements
        .iter()
        .filter(|e| !e.exiting && e.path.starts_with(&prefix))
        .filter_map(|e| e.text.clone())
        .collect()
}

fn rendered_reset_disabled(rt: &Panel, id: &str) -> bool {
    let reset_key = format!("keybind-reset-{id}");
    rt.runtime()
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(reset_key.as_str()))
        .unwrap_or_else(|| panic!("missing reset button {reset_key}"))
        .disabled
}

fn rendered_disabled_badge(rt: &Panel, id: &str) -> Option<String> {
    let elements = rt.runtime().elements();
    let badge_key = format!("keybind-disabled-badge-{id}");
    let badge_path = elements
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(badge_key.as_str()))
        .map(|e| e.path.clone())?;
    let prefix = format!("{badge_path}/");
    elements
        .iter()
        .find(|e| !e.exiting && e.path.starts_with(&prefix) && e.text.is_some())
        .and_then(|e| e.text.clone())
}

struct RowExpect<'a> {
    reset_disabled: bool,
    badge: Option<&'a str>,
    desc: &'a str,
    forbidden: &'a [&'a str],
}

fn assert_row(rt: &Panel, id: &str, expect: RowExpect<'_>) {
    assert_eq!(
        rendered_reset_disabled(rt, id),
        expect.reset_disabled,
        "{id}: unexpected reset button disabled state"
    );
    assert_eq!(
        rendered_disabled_badge(rt, id).as_deref(),
        expect.badge,
        "{id}: unexpected disabled warning badge"
    );
    let texts = rendered_row_texts(rt, id);
    assert!(
        texts.iter().any(|t| t.contains(expect.desc)),
        "{id}: expected text containing `{}`, got {texts:?}",
        expect.desc
    );
    for forbidden in expect.forbidden {
        assert!(
            texts.iter().all(|t| !t.contains(forbidden)),
            "{id}: unexpected text containing `{forbidden}`, got {texts:?}"
        );
    }
}

fn set_and_step(rt: &mut Panel, id: &str, chord: &str) {
    let _ = rt.update_state(|state, _| {
        state.set_keybind(id, chord);
        true
    });
    step_recording(rt);
}

fn reset_and_step(rt: &mut Panel, id: &str) {
    let _ = rt.update_state(|state, _| {
        state.reset_keybind(id);
        true
    });
    step_recording(rt);
}

fn assert_entry_override(
    entry: &kylver_settings::KeybindEntry,
    chord: &str,
    disabled_aliases: &[&str],
    disabled_default: Option<&str>,
) {
    assert_eq!(
        (
            entry.current_chord.as_str(),
            entry.active_aliases.as_slice(),
            entry.disabled_aliases(),
            entry.disabled_default_chord(),
            entry.overridden,
        ),
        (
            chord,
            &[][..],
            disabled_aliases.to_vec(),
            disabled_default,
            true,
        )
    );
}

fn assert_close_default(rt: &mut Panel) {
    rt.inspect_state(|s| {
        let close = keybind(s, "window_close");
        assert_eq!(
            (
                close.current_chord.as_str(),
                close.active_aliases.as_slice(),
                close.disabled_aliases(),
                close.disabled_default_chord(),
                close.overridden,
            ),
            ("Mod+W", &["Mod+Q".to_owned()][..], Vec::new(), None, false,)
        );
        assert!(kylver_settings::pages::keybinds::matches_search(s, "mod+q"));
    });
    assert_row(
        rt,
        "window_close",
        RowExpect {
            reset_disabled: true,
            badge: None,
            desc: "Also: Mod + Q.",
            forbidden: &["Disabled"],
        },
    );
}

fn assert_close_alias_conflict(rt: &mut Panel) {
    set_and_step(rt, "launcher_toggle", "Mod+Q");
    rt.inspect_state(|s| {
        let launcher = keybind(s, "launcher_toggle");
        let close = keybind(s, "window_close");
        assert_eq!(
            (
                launcher.conflict_with.as_slice(),
                close.conflict_with.as_slice()
            ),
            (
                &["window_close".to_owned()][..],
                &["launcher_toggle".to_owned()][..]
            )
        );
    });

    set_and_step(rt, "window_close", "Mod+W");
    rt.inspect_state(|s| {
        let launcher = keybind(s, "launcher_toggle");
        let close = keybind(s, "window_close");
        assert!(launcher.conflict_with.is_empty() && close.conflict_with.is_empty());
        assert!(close.overridden);
    });
    assert_row(
        rt,
        "window_close",
        RowExpect {
            reset_disabled: false,
            badge: Some("Alias disabled"),
            desc: "Disabled alias: Mod + Q.",
            forbidden: &["Also:"],
        },
    );
}

#[test]
fn explicit_default_chord_marks_alias_disabled_enables_reset_and_tracks_alias_conflicts() {
    let (_host, mut rt) = open_page(SettingsPage::Keybinds);
    step_recording(&mut rt);

    assert_close_default(&mut rt);

    set_and_step(&mut rt, "window_close", "Mod+W");
    rt.inspect_state(|s| {
        assert_entry_override(keybind(s, "window_close"), "Mod+W", &["Mod+Q"], None);
        assert!(kylver_settings::pages::keybinds::matches_search(s, "mod+q"));
    });
    assert_row(
        &rt,
        "window_close",
        RowExpect {
            reset_disabled: false,
            badge: Some("Alias disabled"),
            desc: "Disabled alias: Mod + Q.",
            forbidden: &["Also:", "Disabled default"],
        },
    );

    reset_and_step(&mut rt, "window_close");
    assert_close_default(&mut rt);
    assert_close_alias_conflict(&mut rt);
}

#[test]
fn alias_chord_override_excludes_active_alias_and_notes_dropped_default() {
    let (_host, mut rt) = open_page(SettingsPage::Keybinds);
    step_recording(&mut rt);

    // Overriding a single-alias action to its alias chord drops the primary default only.
    for chord in ["Mod+Q", "super+q"] {
        set_and_step(&mut rt, "window_close", chord);
        rt.inspect_state(|s| {
            assert_entry_override(keybind(s, "window_close"), "Mod+Q", &[], Some("Mod+W"));
        });
        assert_row(
            &rt,
            "window_close",
            RowExpect {
                reset_disabled: false,
                badge: Some("Default disabled"),
                desc: "Disabled default: Mod + W.",
                forbidden: &["Disabled alias", "Disabled aliases", "Also:"],
            },
        );
    }

    reset_and_step(&mut rt, "window_close");
    assert_close_default(&mut rt);

    // Rebinding a single-chord action without aliases shows no disabled warning badge.
    set_and_step(&mut rt, "launcher_toggle", "Mod+D");
    rt.inspect_state(|s| {
        assert_entry_override(keybind(s, "launcher_toggle"), "Mod+D", &[], None);
    });
    assert_row(
        &rt,
        "launcher_toggle",
        RowExpect {
            reset_disabled: false,
            badge: None,
            desc: "Open or close the application launcher.",
            forbidden: &["Disabled"],
        },
    );
}

#[test]
fn multi_alias_and_raw_alias_overrides_exclude_active_chord() {
    let (_host, mut rt) = open_page(SettingsPage::Keybinds);
    step_recording(&mut rt);

    assert_row(
        &rt,
        "workspace_up",
        RowExpect {
            reset_disabled: true,
            badge: None,
            desc: "Also: Mod + Prior, Mod + Page_Up, Mod + U.",
            forbidden: &["Disabled"],
        },
    );

    set_and_step(&mut rt, "workspace_up", "Mod+U");
    rt.inspect_state(|s| {
        assert_entry_override(
            keybind(s, "workspace_up"),
            "Mod+U",
            &["Mod+Prior", "Mod+Page_Up"],
            Some("Mod+Shift+Tab"),
        );
    });
    assert_row(
        &rt,
        "workspace_up",
        RowExpect {
            reset_disabled: false,
            badge: Some("Aliases disabled"),
            desc: "Disabled default: Mod + Shift + Tab. Disabled aliases: Mod + Prior, Mod + Page_Up.",
            forbidden: &["Mod + U.", "Also:"],
        },
    );

    reset_and_step(&mut rt, "workspace_up");
    assert_row(
        &rt,
        "workspace_up",
        RowExpect {
            reset_disabled: true,
            badge: None,
            desc: "Also: Mod + Prior, Mod + Page_Up, Mod + U.",
            forbidden: &["Disabled"],
        },
    );

    // Raw non-canonical overrides from keybinds.toml still match canonically.
    let raw_overrides = kylver_luau::KeybindOverrides::from_toml_str(
        "[bindings]\nwindow_close = \"super+q\"\nworkspace_up = \"super+u\"\n",
    )
    .expect("parse raw keybind overrides");
    let raw_entries = kylver_settings::resolve_keybind_entries(&raw_overrides);
    let raw_close = raw_entries
        .iter()
        .find(|entry| entry.id == "window_close")
        .expect("window_close entry");
    assert_entry_override(raw_close, "super+q", &[], Some("Mod+W"));
    let raw_up = raw_entries
        .iter()
        .find(|entry| entry.id == "workspace_up")
        .expect("workspace_up entry");
    assert_entry_override(
        raw_up,
        "super+u",
        &["Mod+Prior", "Mod+Page_Up"],
        Some("Mod+Shift+Tab"),
    );
}

#[test]
fn lockscreen_key_permissions_preserve_mixed_policy_via_power_lock_link() {
    use kylver_luau::LockscreenKeybindPolicy;

    let audio_only = LockscreenKeybindPolicy {
        allow_audio_keys: true,
        allow_media_keys: false,
        allow_brightness_keys: false,
    };
    let host = Arc::new(InMemorySettingsHost::new());
    host.set_lockscreen_keybind_policy(audio_only)
        .expect("seed audio-only lockscreen policy");
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let state = SettingsState::new(trait_host, SettingsPage::Keybinds);
    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create default-size headless panel");

    step_expect_frame(&mut rt, "keybinds lockscreen summary initial");
    assert_eq!(
        rendered_badge_text(&rt, "keybinds-lockscreen-keys-summary").as_deref(),
        Some("1 of 3 allowed")
    );
    assert_reset_explanation_visible(&rt);

    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("lock-screen".to_owned());
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Keybinds)));
    let _ = rt.update_state(|state, _| {
        state.search_query.clear();
        true
    });
    step_expect_frame(&mut rt, "keybinds lockscreen filtered");
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(&mut rt, "keybinds lockscreen filtered settled");
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "keybinds-open-power-lock");
        true
    });
    step_expect_frame(&mut rt, "scroll power lock link into view");
    click_control(
        &mut rt,
        "keybinds-open-power-lock",
        "open Power & Lock from Keybinds",
    );
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::PowerLock);
    assert!(rt.inspect_state(|s| s.search_query.text.is_empty()));
    assert_lock_keys_scrolled_into_view(&mut rt, "deep link");
    verify_audio_toggle_and_reset(&mut rt, &host, audio_only);
}

fn verify_audio_toggle_and_reset(
    rt: &mut Panel,
    host: &InMemorySettingsHost,
    audio_only: kylver_luau::LockscreenKeybindPolicy,
) {
    click_control(
        rt,
        "settings-switch-power-lock-allow-audio-keys",
        "disable Volume & mute",
    );
    assert_eq!(
        host.lockscreen_keybind_policy(),
        kylver_luau::LockscreenKeybindPolicy {
            allow_audio_keys: false,
            allow_media_keys: false,
            allow_brightness_keys: false,
        }
    );
    click_control(
        rt,
        "settings-switch-power-lock-allow-audio-keys",
        "re-enable Volume & mute",
    );
    assert_eq!(host.lockscreen_keybind_policy(), audio_only);

    verify_media_widget_independence(rt, host, audio_only);
    verify_reset_restores_all_three(rt, host, audio_only);
}

#[test]
fn cold_launch_power_lock_keys_deep_link_scrolls_and_clears_target() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let target = kylver_settings::parse_page_target("power-lock#lock-keys")
        .expect("parse power-lock#lock-keys target");
    let state = SettingsState::new(host, target);
    assert_eq!(
        state.pending_scroll_target.as_deref(),
        Some("power-lock-keys-section")
    );
    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create default-size headless panel");

    step_expect_frame(&mut rt, "cold launch initial frame");
    assert_lock_keys_scrolled_into_view(&mut rt, "cold launch");
}

fn assert_lock_keys_scrolled_into_view(rt: &mut Panel, ctx: &str) {
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(rt, &format!("{ctx} settled frame"));
    assert_eq!(rt.inspect_state(|s| s.pending_scroll_target.clone()), None);
    assert_visible_in_page_scroll(rt, "power-lock-keys-heading", &format!("{ctx} heading"));
    assert_visible_in_page_scroll(rt, "power-lock-keys-card", &format!("{ctx} card"));
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "{ctx}: unexpected live_only warnings: {:?}",
        rt.runtime().live_only_warnings()
    );
}

fn assert_visible_in_page_scroll(rt: &Panel, key: &str, ctx: &str) {
    let elements = rt.runtime().elements();
    let find_rect = |target: &str| {
        elements
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some(target))
            .map(|el| el.rect)
            .unwrap_or_else(|| panic!("{ctx}: missing element `{target}`"))
    };
    let viewport = find_rect("settings-page-scroll");
    let item = find_rect(key);
    let eps = 2.0;
    assert!(
        item[1] >= viewport[1] - eps && item[1] + item[3] <= viewport[1] + viewport[3] + eps,
        "{ctx}: `{key}` rect {item:?} must be fully visible inside viewport {viewport:?}"
    );
}

fn verify_media_widget_independence(
    rt: &mut Panel,
    host: &InMemorySettingsHost,
    audio_only: kylver_luau::LockscreenKeybindPolicy,
) {
    assert!(host.shell_config().lock.show_media_widget);
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in(
            "settings-page-scroll",
            "settings-switch-power-lock-show-media",
        );
        true
    });
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(rt, "scroll to media widget toggle");
    click_control(
        rt,
        "settings-switch-power-lock-show-media",
        "hide lock-screen media widget",
    );
    assert!(!host.shell_config().lock.show_media_widget);
    assert_eq!(host.lockscreen_keybind_policy(), audio_only);

    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "power-lock-keys-section");
        true
    });
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(rt, "scroll back to lock-screen keys");

    click_control(
        rt,
        "settings-switch-power-lock-allow-media-keys",
        "enable Playback keys",
    );
    assert_eq!(
        host.lockscreen_keybind_policy(),
        kylver_luau::LockscreenKeybindPolicy {
            allow_audio_keys: true,
            allow_media_keys: true,
            allow_brightness_keys: false,
        }
    );
    assert!(!host.shell_config().lock.show_media_widget);

    click_control(
        rt,
        "settings-switch-power-lock-allow-brightness-keys",
        "enable Brightness keys",
    );
    assert_eq!(
        host.lockscreen_keybind_policy(),
        kylver_luau::LockscreenKeybindPolicy::default()
    );
    assert!(!host.shell_config().lock.show_media_widget);
}

fn verify_reset_restores_all_three(
    rt: &mut Panel,
    host: &InMemorySettingsHost,
    audio_only: kylver_luau::LockscreenKeybindPolicy,
) {
    let _ = rt.update_state(|state, _| {
        state.set_lockscreen_keybind_policy(audio_only);
        state.navigate_to(SettingsPage::Keybinds);
        state.search_query.replace_text("reset".to_owned());
        true
    });
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Keybinds)));
    let _ = rt.update_state(|state, _| {
        state.search_query.clear();
        true
    });
    step_expect_frame(rt, "keybinds reset filtered");
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(rt, "keybinds reset filtered settled");
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "keybinds-reset-all");
        true
    });
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(rt, "keybinds reset scrolled");
    assert_reset_explanation_visible(rt);
    click_control(rt, "keybinds-reset-all", "reset all keybinds");
    assert_eq!(
        host.lockscreen_keybind_policy(),
        kylver_luau::LockscreenKeybindPolicy::default()
    );
    let _ = rt.update_state(|state, _| {
        state.search_query.clear();
        true
    });
    step_expect_frame(rt, "keybinds after reset");
    assert_eq!(
        rendered_badge_text(rt, "keybinds-lockscreen-keys-summary").as_deref(),
        Some("3 of 3 allowed")
    );
}

fn rendered_badge_text(rt: &Panel, key: &str) -> Option<String> {
    let elements = rt.runtime().elements();
    let badge_path = elements
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| e.path.clone())?;
    let prefix = format!("{badge_path}/");
    elements
        .iter()
        .find(|e| !e.exiting && e.path.starts_with(&prefix) && e.text.is_some())
        .and_then(|e| e.text.clone())
}

fn assert_reset_explanation_visible(rt: &Panel) {
    let text = rt
        .runtime()
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("keybinds-reset-all-description"))
        .and_then(|e| e.text)
        .expect("missing keybinds-reset-all-description text");
    for expected in ["Volume & mute", "Playback", "Brightness", "all allowed"] {
        assert!(
            text.contains(expected),
            "Reset All description must mention `{expected}`, got `{text}`"
        );
    }
}
