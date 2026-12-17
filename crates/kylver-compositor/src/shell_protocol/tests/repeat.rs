// SPDX-License-Identifier: MIT

use super::*;

use kylver_core::Action;
use kylver_luau::{KeybindOverrides, LockscreenKeybindPolicy};
use kylver_tokens::{InputConfig, InputConfigStore, KeyboardConfig};
use smithay::backend::input::{KeyState, Keycode};
use std::time::{Duration, Instant};

#[derive(Default)]
struct RepeatShellClient {
    manager: Option<ClientManager>,
    shell_commands: Vec<(u32, String, String, String)>,
}

delegate_dispatch!(RepeatShellClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for RepeatShellClient {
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

delegate_dispatch!(RepeatShellClient: [ClientManager: ()] => TestDispatch);

impl HandleEvent<ClientManager> for RepeatShellClient {
    fn handle(
        &mut self,
        event: ClientManagerEvent,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
        if let ClientManagerEvent::ShellCommand {
            seq,
            target,
            action,
            args_json,
        } = event
        {
            self.shell_commands.push((seq, target, action, args_json));
        }
    }
}

const KEY_MUTE: u32 = 113 + 8;
const KEY_VOL_UP: u32 = 115 + 8;

#[test]
fn compositor_key_repeat_timer_repeats_held_volume_stops_on_release_or_lock_policy_and_ignores_seq_zero_replies()
 {
    let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let mut display = Display::<KylverState>::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-key-repeat-timer-test".to_owned(),
        kylver_core::Size::new(1280, 720),
        false,
        None,
        Some(&workflows_root),
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;
    // Configure deterministic repeat_delay = 250ms, repeat_rate = 20 Hz (50ms interval).
    state.set_input_store(InputConfigStore::in_memory(InputConfig {
        keyboard: KeyboardConfig {
            repeat_delay: 250,
            repeat_rate: 20,
            ..KeyboardConfig::default()
        },
        ..InputConfig::default()
    }));

    let (srv, cli) = UnixStream::pair().expect("socket pair");
    let _handle = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let conn = Connection::from_socket(cli).expect("connect shell");
    let mut queue = conn.new_event_queue::<RepeatShellClient>();
    let qh = queue.handle();
    let mut client = RepeatShellClient::default();
    let _reg = conn.display().get_registry(&qh, ());

    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    let mgr = client.manager.clone().expect("shell manager bound");

    // Non-blocking hardening check: unsolicited `shell_reply(seq=0, ...)` must be dropped
    // instead of accumulating in `completed_replies`.
    mgr.shell_reply(0, 1, "{}".to_owned());
    mgr.shell_reply(7, 1, r#"{"ok":true}"#.to_owned());
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    let replies = state.shell.take_shell_replies();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].seq, 7);

    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };
    let t0 = Instant::now();

    discrete_mute(&mut f, t0);
    let t1 = t0 + Duration::from_millis(50);
    volume_repeat(&mut f, t1);
    locked_repeat(&mut f, t1);
}

fn discrete_mute(f: &mut Fixture<'_, RepeatShellClient>, t0: Instant) {
    // 1. Holding discrete XF86AudioMute must NEVER arm the repeat timer.
    f.state
        .handle_key_event_at(Keycode::new(KEY_MUTE), KeyState::Pressed, 10, t0);
    assert_eq!(f.state.next_key_repeat_deadline(t0), None);
    assert!(!f.state.poll_key_repeat(t0 + Duration::from_secs(1)));
    f.state.handle_key_event_at(
        Keycode::new(KEY_MUTE),
        KeyState::Released,
        11,
        t0 + Duration::from_millis(20),
    );
    f.pump();
    assert_eq!(
        f.client.shell_commands,
        vec![(
            0,
            "audio".to_owned(),
            "toggle-mute".to_owned(),
            "[]".to_owned()
        )],
        "discrete XF86AudioMute must fire exactly once with zero repeat ticks"
    );
    f.client.shell_commands.clear();
}

fn volume_repeat(f: &mut Fixture<'_, RepeatShellClient>, t1: Instant) {
    // 2. Holding XF86AudioRaiseVolume arms timer at repeat_delay (250ms) and fires at 20 Hz (50ms).
    f.state
        .handle_key_event_at(Keycode::new(KEY_VOL_UP), KeyState::Pressed, 20, t1);
    assert_eq!(
        f.state.next_key_repeat_deadline(t1),
        Some(Duration::from_millis(250))
    );
    // Before repeat_delay elapses: no repeat tick.
    assert!(!f.state.poll_key_repeat(t1 + Duration::from_millis(249)));
    // At +250ms: first repeat tick fires, next scheduled in 50ms.
    assert!(f.state.poll_key_repeat(t1 + Duration::from_millis(250)));
    assert_eq!(
        f.state
            .next_key_repeat_deadline(t1 + Duration::from_millis(250)),
        Some(Duration::from_millis(50))
    );
    // At +350ms (+100ms later): two more ticks fire (at +300ms and +350ms).
    assert!(f.state.poll_key_repeat(t1 + Duration::from_millis(350)));
    // Releasing the key disarms the repeat timer immediately.
    f.state.handle_key_event_at(
        Keycode::new(KEY_VOL_UP),
        KeyState::Released,
        21,
        t1 + Duration::from_millis(360),
    );
    assert_eq!(
        f.state
            .next_key_repeat_deadline(t1 + Duration::from_millis(360)),
        None
    );
    assert!(!f.state.poll_key_repeat(t1 + Duration::from_millis(500)));

    f.pump();
    // 1 initial press + 3 repeat ticks = 4 volume-step commands.
    assert_eq!(f.client.shell_commands.len(), 4);
    assert!(f.client.shell_commands.iter().all(|(seq, tgt, act, args)| {
        *seq == 0 && tgt == "audio" && act == "volume-step" && args == "[5]"
    }));
}

fn locked_repeat(f: &mut Fixture<'_, RepeatShellClient>, t1: Instant) {
    // 3. Held volume key while locked stops repeating immediately if `allow_audio_keys = false`.
    f.client.shell_commands.clear();
    f.state.dispatch(Action::LockSession);
    assert!(f.state.is_session_locked());
    let t2 = t1 + Duration::from_millis(600);
    f.state
        .handle_key_event_at(Keycode::new(KEY_VOL_UP), KeyState::Pressed, 30, t2);
    assert!(f.state.next_key_repeat_deadline(t2).is_some());
    // One repeat tick succeeds while allow_audio_keys == true.
    assert!(f.state.poll_key_repeat(t2 + Duration::from_millis(250)));

    // Disable allow_audio_keys -> next repeat poll must disarm and emit nothing.
    f.state.workflow_registry.set_overrides(KeybindOverrides {
        lockscreen: LockscreenKeybindPolicy {
            allow_audio_keys: false,
            allow_media_keys: true,
            allow_brightness_keys: true,
        },
        ..KeybindOverrides::default()
    });
    assert!(!f.state.poll_key_repeat(t2 + Duration::from_millis(300)));
    assert_eq!(
        f.state
            .next_key_repeat_deadline(t2 + Duration::from_millis(300)),
        None
    );
    f.state.handle_key_event_at(
        Keycode::new(KEY_VOL_UP),
        KeyState::Released,
        31,
        t2 + Duration::from_millis(310),
    );
    f.pump();
    assert_eq!(
        f.client.shell_commands.len(),
        2,
        "expected initial locked press + 1 repeat before policy disabled audio keys"
    );
}
