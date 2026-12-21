// SPDX-License-Identifier: MIT

use super::*;

use kylver_core::{Action, WindowId};
use kylver_luau::{KeybindOverrides, LockscreenKeybindPolicy};
use kylver_protocol::ipc::CompositorSnapshot;
use smithay::backend::input::{KeyState, Keycode};

#[derive(Default)]
struct HardwareShellClient {
    manager: Option<ClientManager>,
    shell_commands: Vec<(u32, String, String, String)>,
    bar_commands: Vec<String>,
    snapshots: Vec<CompositorSnapshot>,
}

delegate_dispatch!(HardwareShellClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for HardwareShellClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "kylver_shell_manager_v1"
        {
            self.manager = Some(registry.bind::<ClientManager, _, _>(name, version.min(5), qh, ()));
        }
    }
}

delegate_dispatch!(HardwareShellClient: [ClientManager: ()] => TestDispatch);

impl HandleEvent<ClientManager> for HardwareShellClient {
    fn handle(
        &mut self,
        event: ClientManagerEvent,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
        match event {
            ClientManagerEvent::ShellCommand {
                seq,
                target,
                action,
                args_json,
            } => {
                self.shell_commands.push((seq, target, action, args_json));
            }
            ClientManagerEvent::BarCommand { action } => {
                self.bar_commands.push(action);
            }
            ClientManagerEvent::StateSnapshot { json_payload } => {
                if let Ok(snap) = serde_json::from_str::<CompositorSnapshot>(&json_payload) {
                    self.snapshots.push(snap);
                }
            }
            ClientManagerEvent::StateSnapshotFd { memfd, byte_size } => {
                if let Ok(json_payload) = super::read_shell_reply_memfd(memfd, byte_size)
                    && let Ok(snap) = serde_json::from_str::<CompositorSnapshot>(&json_payload)
                {
                    self.snapshots.push(snap);
                }
            }
            _ => {}
        }
    }
}

// Linux evdev + 8 = XKB keycodes:
// Super_L = 125+8=133, Shift_L = 42+8=50, Return = 28+8=36, V = 47+8=55,
// '6'..'9' = 7..=10 + 8 = 15..=18,
// XF86AudioMute = 113+8=121, XF86AudioRaiseVolume = 115+8=123,
// XF86MonBrightnessUp = 225+8=233, CapsLock = 58+8=66, NumLock = 69+8=77.
const KEY_SUPER_L: u32 = 125 + 8;
const KEY_SHIFT_L: u32 = 42 + 8;
const KEY_RETURN: u32 = 28 + 8;
const KEY_V: u32 = 47 + 8;
const KEY_B: u32 = 48 + 8;
const KEY_P: u32 = 25 + 8;
const KEY_1: u32 = 2 + 8;
const KEY_6: u32 = 7 + 8;
const KEY_9: u32 = 10 + 8;
const KEY_MUTE: u32 = 113 + 8;
const KEY_VOL_UP: u32 = 115 + 8;
const KEY_BRIGHT_UP: u32 = 225 + 8;
const KEY_CAPSLOCK: u32 = 58 + 8;
const KEY_NUMLOCK: u32 = 69 + 8;

#[test]
fn hardware_keys_lockscreen_allowlist_repeat_filtering_workspaces_and_keyboard_locks() {
    let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let mut display = Display::<KylverState>::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-hw-keys-test".to_owned(),
        kylver_core::Size::new(1280, 720),
        false,
        None,
        Some(&workflows_root),
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;

    let (srv, cli) = UnixStream::pair().expect("socket pair");
    let _handle = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let conn = Connection::from_socket(cli).expect("connect shell");
    let mut queue = conn.new_event_queue::<HardwareShellClient>();
    let qh = queue.handle();
    let mut client = HardwareShellClient::default();
    let _reg = conn.display().get_registry(&qh, ());

    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert!(client.manager.is_some(), "shell manager must bind");

    workspace_keys(&mut state);
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    hardware_keys(&mut f);
    assert_shell_commands(f.client, f.state);

    keyboard_locks(&mut f);
    locked_shortcuts(&mut f);
    disable_audio_keys(&mut f);
}

fn workspace_keys(state: &mut KylverState) {
    // 1. Mod+6..9 and Mod+Shift+9 work via handle_key_event on bundled workflows/keybinds.
    let win_id = WindowId(42);
    state.dispatch(Action::WindowAdded { id: win_id });
    assert_eq!(state.core.active_workspace(), 1);
    state.handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(KEY_6), KeyState::Pressed, 11);
    state.handle_key_event(Keycode::new(KEY_6), KeyState::Released, 12);
    assert_eq!(state.core.active_workspace(), 6);
    state.handle_key_event(Keycode::new(KEY_1), KeyState::Pressed, 13);
    state.handle_key_event(Keycode::new(KEY_1), KeyState::Released, 14);
    assert_eq!(state.core.active_workspace(), 1);
    state.handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Pressed, 15);
    state.handle_key_event(Keycode::new(KEY_9), KeyState::Pressed, 16);
    state.handle_key_event(Keycode::new(KEY_9), KeyState::Released, 17);
    state.handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Released, 18);
    state.handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Released, 19);
    assert_eq!(state.core.workspace_window_order(9), vec![win_id]);
}

fn hardware_keys(f: &mut Fixture<'_, HardwareShellClient>) {
    // 2. Hardware XF86 keys + Mod+Shift+B/P/V emit shell_command(seq=0) / bar_command with ZERO process spawns.
    f.client.shell_commands.clear();
    f.client.bar_commands.clear();
    f.state.spawned_commands.clear();

    // Press XF86AudioRaiseVolume + repeat while held (both must fire).
    f.state
        .handle_key_event(Keycode::new(KEY_VOL_UP), KeyState::Pressed, 20);
    f.state
        .handle_key_event(Keycode::new(KEY_VOL_UP), KeyState::Pressed, 21);
    f.state
        .handle_key_event(Keycode::new(KEY_VOL_UP), KeyState::Released, 22);

    // Press XF86AudioMute + repeat while held (only initial press fires).
    f.state
        .handle_key_event(Keycode::new(KEY_MUTE), KeyState::Pressed, 23);
    f.state
        .handle_key_event(Keycode::new(KEY_MUTE), KeyState::Pressed, 24);
    f.state
        .handle_key_event(Keycode::new(KEY_MUTE), KeyState::Released, 25);

    // Press XF86MonBrightnessUp.
    f.state
        .handle_key_event(Keycode::new(KEY_BRIGHT_UP), KeyState::Pressed, 26);
    f.state
        .handle_key_event(Keycode::new(KEY_BRIGHT_UP), KeyState::Released, 27);

    // Press Mod+Shift+B (bar toggle) and Mod+Shift+P (power menu).
    f.state
        .handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Pressed, 28);
    f.state
        .handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Pressed, 29);
    f.state
        .handle_key_event(Keycode::new(KEY_B), KeyState::Pressed, 30);
    f.state
        .handle_key_event(Keycode::new(KEY_B), KeyState::Released, 31);
    f.state
        .handle_key_event(Keycode::new(KEY_P), KeyState::Pressed, 32);
    f.state
        .handle_key_event(Keycode::new(KEY_P), KeyState::Released, 33);
    f.state
        .handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Released, 34);
    f.state
        .handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Released, 35);

    f.pump();
}

fn assert_shell_commands(client: &HardwareShellClient, state: &KylverState) {
    assert!(
        state.spawned_commands.is_empty(),
        "hardware & shell keys must NEVER spawn OS processes: {:?}",
        state.spawned_commands
    );
    assert_eq!(client.bar_commands, vec!["toggle".to_owned()]);
    assert_eq!(
        client.shell_commands,
        vec![
            (
                0,
                "audio".to_owned(),
                "volume-step".to_owned(),
                "[5]".to_owned()
            ),
            (
                0,
                "audio".to_owned(),
                "volume-step".to_owned(),
                "[5]".to_owned()
            ),
            (
                0,
                "audio".to_owned(),
                "toggle-mute".to_owned(),
                "[]".to_owned()
            ),
            (
                0,
                "brightness".to_owned(),
                "display-step".to_owned(),
                "[5]".to_owned()
            ),
            (
                0,
                "luau-modal".to_owned(),
                "open".to_owned(),
                r#"["menu.power",{}]"#.to_owned()
            ),
        ]
    );
}

fn keyboard_locks(f: &mut Fixture<'_, HardwareShellClient>) {
    // 3. Caps Lock & Num Lock toggles update CompositorSnapshot.keyboard_locks and push snapshots.
    assert!(!f.state.keyboard_locks.caps_lock && !f.state.keyboard_locks.num_lock);
    f.state
        .handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Pressed, 40);
    f.state
        .handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Released, 41);
    f.state
        .handle_key_event(Keycode::new(KEY_NUMLOCK), KeyState::Pressed, 42);
    f.state
        .handle_key_event(Keycode::new(KEY_NUMLOCK), KeyState::Released, 43);
    f.pump();
    assert!(f.state.keyboard_locks.caps_lock);
    assert!(f.state.keyboard_locks.num_lock);
    let latest_snap = f.client.snapshots.last().expect("snapshot after lock keys");
    assert!(latest_snap.keyboard_locks.caps_lock);
    assert!(latest_snap.keyboard_locks.num_lock);
}

fn locked_shortcuts(f: &mut Fixture<'_, HardwareShellClient>) {
    // 4. Locked session: XF86AudioMute passes when enabled, blocked when allow_audio_keys = false,
    //    while Mod+Return and Mod+Shift+V are strictly blocked.
    f.state.dispatch(Action::LockSession);
    assert!(f.state.is_session_locked());
    f.client.shell_commands.clear();
    f.state.spawned_commands.clear();

    // Allowed audio mute while locked.
    f.state
        .handle_key_event(Keycode::new(KEY_MUTE), KeyState::Pressed, 50);
    f.state
        .handle_key_event(Keycode::new(KEY_MUTE), KeyState::Released, 51);

    // Blocked Mod+Return and Mod+Shift+V while locked.
    f.state
        .handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Pressed, 52);
    f.state
        .handle_key_event(Keycode::new(KEY_RETURN), KeyState::Pressed, 53);
    f.state
        .handle_key_event(Keycode::new(KEY_RETURN), KeyState::Released, 54);
    f.state
        .handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Pressed, 55);
    f.state
        .handle_key_event(Keycode::new(KEY_V), KeyState::Pressed, 56);
    f.state
        .handle_key_event(Keycode::new(KEY_V), KeyState::Released, 57);
    f.state
        .handle_key_event(Keycode::new(KEY_SHIFT_L), KeyState::Released, 58);
    f.state
        .handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Released, 59);

    f.pump();
    assert!(
        f.state.spawned_commands.is_empty(),
        "Mod+Return must be blocked while locked"
    );
    assert_eq!(
        f.client.shell_commands,
        vec![(
            0,
            "audio".to_owned(),
            "toggle-mute".to_owned(),
            "[]".to_owned()
        )],
        "only allowlisted XF86AudioMute should dispatch while locked"
    );
}

fn disable_audio_keys(f: &mut Fixture<'_, HardwareShellClient>) {
    // Disable allow_audio_keys in workflow overrides -> XF86AudioMute must now be blocked too!
    f.client.shell_commands.clear();
    f.state.workflow_registry.set_overrides(KeybindOverrides {
        lockscreen: LockscreenKeybindPolicy {
            allow_audio_keys: false,
            allow_media_keys: true,
            allow_brightness_keys: true,
        },
        ..KeybindOverrides::default()
    });
    f.state
        .handle_key_event(Keycode::new(KEY_MUTE), KeyState::Pressed, 60);
    f.state
        .handle_key_event(Keycode::new(KEY_MUTE), KeyState::Released, 61);
    f.pump();
    assert!(
        f.client.shell_commands.is_empty(),
        "XF86AudioMute must be blocked while locked when allow_audio_keys = false"
    );
}

#[test]
fn terminal_shortcut_splits_flags_and_notifies_when_missing() {
    let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let mut display = Display::<KylverState>::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-term-fallback-test".to_owned(),
        kylver_core::Size::new(1280, 720),
        false,
        None,
        Some(&workflows_root),
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;

    let (srv, cli) = UnixStream::pair().expect("socket pair");
    let _handle = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let conn = Connection::from_socket(cli).expect("connect shell");
    let mut queue = conn.new_event_queue::<HardwareShellClient>();
    let qh = queue.handle();
    let mut client = HardwareShellClient::default();
    let _reg = conn.display().get_registry(&qh, ());

    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert!(client.manager.is_some(), "shell manager must bind");

    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    let missing_bin = "kylver-missing-terminal";
    f.state.terminal_cmd = format!("{missing_bin} --gtk-single-instance=false");
    f.state.spawned_commands.clear();
    f.client.shell_commands.clear();
    tap_mod_return(&mut f, 10);
    assert_eq!(
        f.state.spawned_commands,
        vec![(
            missing_bin.to_owned(),
            vec!["--gtk-single-instance=false".to_owned()],
        )],
        "Mod+Return must split launch flags cleanly"
    );
    f.pump();
    assert_terminal_notify(
        &f.client.shell_commands,
        "Terminal launch failed",
        &[missing_bin, "ghostty", "$TERMINAL", "$KYLVER_DEV_TERMINAL"],
    );

    assert_missing_terminal_notification(&mut f);
}

fn assert_terminal_notify(
    commands: &[(u32, String, String, String)],
    summary: &str,
    terms: &[&str],
) {
    assert_eq!(commands.len(), 1);
    let (seq, target, action, args_json) = &commands[0];
    assert_eq!(*seq, 0);
    assert_eq!(target, "notifications");
    assert_eq!(action, "notify");
    let args: Vec<String> = serde_json::from_str(args_json).expect("valid notify args");
    assert_eq!(args[0], summary);
    for term in terms {
        assert!(
            args[1].contains(term),
            "notify body missing {term}: {}",
            args[1]
        );
    }
}

fn assert_missing_terminal_notification(f: &mut Fixture<'_, HardwareShellClient>) {
    f.state.terminal_cmd.clear();
    f.state.spawned_commands.clear();
    f.client.shell_commands.clear();
    tap_mod_return(f, 20);
    f.pump();
    assert!(f.state.spawned_commands.is_empty());
    assert_terminal_notify(
        &f.client.shell_commands,
        "No terminal emulator found",
        &["ghostty", "$TERMINAL", "$KYLVER_DEV_TERMINAL"],
    );

    f.client.shell_commands.clear();
    f.state.dispatch(Action::LockSession);
    assert!(f.state.is_session_locked());
    tap_mod_return(f, 30);
    f.pump();
    assert!(f.state.spawned_commands.is_empty());
    assert!(f.client.shell_commands.is_empty());
}

fn tap_mod_return(f: &mut Fixture<'_, HardwareShellClient>, base_time: u32) {
    f.state
        .handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Pressed, base_time);
    f.state
        .handle_key_event(Keycode::new(KEY_RETURN), KeyState::Pressed, base_time + 1);
    f.state
        .handle_key_event(Keycode::new(KEY_RETURN), KeyState::Released, base_time + 2);
    f.state
        .handle_key_event(Keycode::new(KEY_SUPER_L), KeyState::Released, base_time + 3);
}
