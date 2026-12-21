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
        assert!(launcher.conflict_with.is_empty());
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

#[test]
fn explicit_default_chord_marks_alias_disabled_enables_reset_and_tracks_alias_conflicts() {
    let (_host, mut rt) = open_page(SettingsPage::Keybinds);

    rt.inspect_state(|s| {
        let close = keybind(s, "window_close");
        assert_eq!(close.current_chord, "Mod+W");
        assert_eq!(close.default_aliases, vec!["Mod+Q"]);
        assert_eq!(close.active_aliases, vec!["Mod+Q"]);
        assert!(close.disabled_aliases().is_empty());
        assert!(!close.overridden);
        assert!(kylver_settings::pages::keybinds::matches_search(s, "mod+q"));
    });

    let _ = rt.update_state(|state, _| {
        state.set_keybind("window_close", "Mod+W");
        true
    });
    rt.inspect_state(|s| {
        let close = keybind(s, "window_close");
        assert_eq!(close.current_chord, "Mod+W");
        assert!(close.active_aliases.is_empty());
        assert_eq!(close.disabled_aliases(), &["Mod+Q".to_owned()]);
        assert!(close.overridden);
        assert!(kylver_settings::pages::keybinds::matches_search(s, "mod+q"));
    });
    step_recording(&mut rt);

    let _ = rt.update_state(|state, _| {
        state.reset_keybind("window_close");
        true
    });
    rt.inspect_state(|s| {
        let close = keybind(s, "window_close");
        assert_eq!(close.current_chord, "Mod+W");
        assert_eq!(close.active_aliases, vec!["Mod+Q"]);
        assert!(close.disabled_aliases().is_empty());
        assert!(!close.overridden);
    });

    let _ = rt.update_state(|state, _| {
        state.set_keybind("launcher_toggle", "Mod+Q");
        true
    });
    rt.inspect_state(|s| {
        let launcher = keybind(s, "launcher_toggle");
        let close = keybind(s, "window_close");
        assert_eq!(launcher.conflict_with, vec!["window_close"]);
        assert_eq!(close.conflict_with, vec!["launcher_toggle"]);
    });
    step_recording(&mut rt);

    let _ = rt.update_state(|state, _| {
        state.set_keybind("window_close", "Mod+W");
        true
    });
    rt.inspect_state(|s| {
        let launcher = keybind(s, "launcher_toggle");
        let close = keybind(s, "window_close");
        assert!(launcher.conflict_with.is_empty());
        assert!(close.conflict_with.is_empty());
        assert!(close.overridden);
    });
}
