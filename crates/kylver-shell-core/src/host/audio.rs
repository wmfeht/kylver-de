// SPDX-License-Identifier: MIT

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use calloop::channel::Sender;
use kylver_services::ServiceHub;

mod change;
mod routing;
pub(super) use change::{Edit, NOT_DEFAULT_ERROR, UNKNOWN_DEVICE_ERROR};

use super::commands::encode_shell_command_reply;
use super::settings::{SettingsRequest, parse_bool_arg, parse_u32_arg, parse_volume_arg};
use super::transport::HostTransport;
use super::{CommandResult, CommandRoute, DeferredShellReply, HostRuntime};

#[cfg(test)]
#[derive(Clone)]
pub(super) struct AudioTestSoundCandidates {
    pub(super) sounds: Vec<String>,
    pub(super) players: Vec<String>,
}

#[cfg(test)]
fn start_configured_audio_test_sound(
    override_candidates: Option<AudioTestSoundCandidates>,
) -> (TestSoundOutcome, Option<Child>) {
    match override_candidates {
        Some(candidates) => {
            let sound_refs: Vec<&str> = candidates.sounds.iter().map(String::as_str).collect();
            let player_refs: Vec<&str> = candidates.players.iter().map(String::as_str).collect();
            start_audio_test_sound(&sound_refs, &player_refs)
        }
        None => start_audio_test_sound(CANDIDATE_SOUNDS, CANDIDATE_PLAYERS),
    }
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn dispatch_deferred_audio_test_sound(
        &self,
        route: CommandRoute<'_>,
        args: &[String],
    ) {
        if !self.hub.pipewire().is_live() {
            self.finish_shell_command_reply(route, Ok(TestSoundOutcome::Offline.to_json()));
            return;
        }
        let target = match routing::resolve_test_sound_target(&self.hub, args) {
            Ok(target) => target,
            Err(detail) => {
                self.finish_shell_command_reply(
                    route,
                    Ok(TestSoundOutcome::PlaybackFailed { detail }.to_json()),
                );
                return;
            }
        };
        let Some(reply_tx) = self.sync_reply_tx.clone() else {
            return;
        };
        #[cfg(test)]
        let override_candidates = self.audio_test_sound_override.clone();
        spawn_deferred_audio_test_sound(&self.hub, reply_tx, route.seq, move || {
            #[cfg(test)]
            {
                if target.is_none() {
                    return start_configured_audio_test_sound(override_candidates);
                }
            }
            start_audio_test_sound_targeted(CANDIDATE_SOUNDS, CANDIDATE_PLAYERS, target.as_ref())
        });
    }

    pub(super) fn handle_settings_audio_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        let live = self.hub.pipewire().is_live();

        let request = SettingsRequest { action, args };
        match action {
            "audio-status" => {
                self.hub.pipewire().refresh_mic_monitor_lease();
                serde_json::to_value(self.hub.pipewire().snapshot())
                    .map_err(|err| format!("failed to serialize audio snapshot: {err}"))
            }

            "audio-set-mic-monitor" => self.handle_audio_mic_monitor(args, live),
            "audio-move-stream" => self.handle_audio_move_sync(args),
            "audio-set-remember-route" => self.handle_audio_remember_route(args),
            "audio-forget-device-routes" => self.handle_audio_forget_device_routes(args),

            "audio-test-sound" => {
                let target = match routing::resolve_test_sound_target(&self.hub, args) {
                    Ok(target) => target,
                    Err(detail) => {
                        return Ok(TestSoundOutcome::PlaybackFailed { detail }.to_json());
                    }
                };
                let outcome = if live {
                    play_audio_test_sound_detached(&self.hub, target.as_ref())
                } else {
                    TestSoundOutcome::Offline
                };
                Ok(outcome.to_json())
            }
            _ => self.edit_audio(request, live),
        }
    }

    fn handle_audio_mic_monitor(&self, args: &[String], live: bool) -> CommandResult {
        let active = parse_bool_arg(args.first().map(String::as_str)).ok_or_else(|| {
            "audio-set-mic-monitor requires boolean argument (\"true\" or \"false\")".to_owned()
        })?;
        let source_id = match args.get(1) {
            Some(raw) if !raw.trim().is_empty() => Some(parse_u32_arg(
                Some(raw),
                "audio-set-mic-monitor source id must be a numeric node id",
            )?),
            _ => None,
        };
        if live {
            self.hub.pipewire().set_mic_monitor_with_runtime(
                &self.hub.runtime_handle(),
                active,
                source_id,
            );
        }
        Ok(serde_json::json!({
            "ok": true,
            "active": active,
            "source_id": source_id,
        }))
    }

    fn edit_audio(&self, request: SettingsRequest<'_>, live: bool) -> CommandResult {
        let edit = Edit::parse(request)?;
        let service = self.hub.pipewire();
        let status = if live {
            self.block_on_settings_future(request.action, edit.deliver(service))??
        } else {
            let mut snapshot = service.snapshot();
            if !edit.apply(&mut snapshot)? {
                return Ok(edit.reply("unchanged"));
            }
            service.set_snapshot(snapshot);
            "applied"
        };
        self.hub.sync_service_snapshots();
        Ok(edit.reply(status))
    }
}

const CANDIDATE_SOUNDS: &[&str] = &[
    "/usr/share/sounds/freedesktop/stereo/audio-volume-change.oga",
    "/usr/share/sounds/freedesktop/stereo/bell.oga",
    "/usr/share/sounds/freedesktop/stereo/complete.oga",
    "/usr/share/sounds/freedesktop/stereo/message.oga",
];
const CANDIDATE_PLAYERS: &[&str] = &["pw-play", "paplay"];
const STARTUP_CHECK_WINDOW: Duration = Duration::from_millis(100);
const STARTUP_POLL_INTERVAL: Duration = Duration::from_millis(5);
const PLAYBACK_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
enum TestSoundOutcome {
    Started { player: String },
    Offline,
    MissingSound,
    UnavailablePlayer,
    PlaybackFailed { detail: String },
}

impl TestSoundOutcome {
    fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Started { player } => serde_json::json!({
                "ok": true,
                "played": true,
                "player": player,
            }),
            Self::Offline => serde_json::json!({
                "ok": true,
                "played": false,
                "reason": "offline",
            }),
            Self::MissingSound => serde_json::json!({
                "ok": true,
                "played": false,
                "reason": "missing_sound",
            }),
            Self::UnavailablePlayer => serde_json::json!({
                "ok": true,
                "played": false,
                "reason": "unavailable_player",
            }),
            Self::PlaybackFailed { detail } => serde_json::json!({
                "ok": true,
                "played": false,
                "reason": "playback_failed",
                "error": detail,
            }),
        }
    }
}

enum PlayerStart {
    Started(Option<Child>),
    NotFound,
    Failed(String),
}

fn play_audio_test_sound_detached(
    hub: &ServiceHub,
    target: Option<&(String, String)>,
) -> TestSoundOutcome {
    let (outcome, running) =
        start_audio_test_sound_targeted(CANDIDATE_SOUNDS, CANDIDATE_PLAYERS, target);
    if let Some(mut child) = running {
        drop(hub.spawn_blocking(move || wait_for_sound(&mut child)));
    }
    outcome
}

fn spawn_deferred_audio_test_sound(
    hub: &ServiceHub,
    reply_tx: Sender<DeferredShellReply>,
    seq: u32,
    start: impl FnOnce() -> (TestSoundOutcome, Option<Child>) + Send + 'static,
) {
    drop(hub.spawn_blocking(move || {
        let (outcome, running) = start();
        send_deferred_audio_reply(seq, &reply_tx, &outcome);
        if let Some(mut child) = running {
            wait_for_sound(&mut child);
        }
    }));
}

fn send_deferred_audio_reply(
    seq: u32,
    reply_tx: &Sender<DeferredShellReply>,
    outcome: &TestSoundOutcome,
) {
    if seq == 0 {
        return;
    }
    let (ok, payload) = encode_shell_command_reply(Ok(outcome.to_json()));
    if reply_tx
        .send(DeferredShellReply { seq, ok, payload })
        .is_err()
    {
        tracing::debug!(
            target: super::LOG_TARGET,
            seq,
            "dropping deferred audio-test-sound shell_reply because shell event loop shut down"
        );
    }
}

#[cfg(test)]
fn start_audio_test_sound(
    sound_candidates: &[&str],
    player_candidates: &[&str],
) -> (TestSoundOutcome, Option<Child>) {
    start_audio_test_sound_targeted(sound_candidates, player_candidates, None)
}

fn start_audio_test_sound_targeted(
    sound_candidates: &[&str],
    player_candidates: &[&str],
    target: Option<&(String, String)>,
) -> (TestSoundOutcome, Option<Child>) {
    let Some(sound_path) = sound_candidates
        .iter()
        .map(Path::new)
        .find(|path| path.is_file())
    else {
        return (TestSoundOutcome::MissingSound, None);
    };
    let mut last_failure = None;
    for &program in player_candidates {
        match try_start_player(program, sound_path, target) {
            PlayerStart::Started(running) => {
                return (
                    TestSoundOutcome::Started {
                        player: program.to_owned(),
                    },
                    running,
                );
            }
            PlayerStart::NotFound => {}
            PlayerStart::Failed(detail) => last_failure = Some(detail),
        }
    }
    let outcome = match last_failure {
        Some(detail) => TestSoundOutcome::PlaybackFailed { detail },
        None => TestSoundOutcome::UnavailablePlayer,
    };
    tracing::debug!(
        target: super::LOG_TARGET,
        ?outcome,
        "audio-test-sound could not start playback"
    );
    (outcome, None)
}

fn try_start_player(
    program: &str,
    sound_path: &Path,
    target: Option<&(String, String)>,
) -> PlayerStart {
    let mut cmd = Command::new(program);
    if let Some((pw_target, sink_name)) = target {
        let base = Path::new(program)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(program);
        if base == "paplay" {
            cmd.arg(format!("--device={sink_name}"));
        } else {
            cmd.arg(format!("--target={pw_target}"));
        }
    }
    cmd.arg(sound_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET")
        .process_group(0);
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return PlayerStart::NotFound,
        Err(err) => return PlayerStart::Failed(format!("{program}: {err}")),
    };
    check_player_startup(program, child)
}

fn check_player_startup(program: &str, mut child: Child) -> PlayerStart {
    // Poll briefly so immediate exit failures (missing daemon, bad file) are reported instead of
    // claiming playback started.
    let deadline = Instant::now() + STARTUP_CHECK_WINDOW;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return PlayerStart::Started(None),
            Ok(Some(status)) => {
                return PlayerStart::Failed(format!("{program} exited with {status}"));
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(STARTUP_POLL_INTERVAL);
            }
            Ok(None) => return PlayerStart::Started(Some(child)),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return PlayerStart::Failed(format!("{program}: {err}"));
            }
        }
    }
}

fn wait_for_sound(child: &mut Child) {
    let deadline = Instant::now() + PLAYBACK_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::*;

    fn write_fixture(path: &Path, body: &str, executable: bool) {
        fs::write(path, body).expect("write fixture");
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod fixture");
    }

    #[test]
    fn missing_sound_is_reported_without_invoking_players() {
        let tmp = TempDir::new().expect("tempdir");
        let missing = tmp.path().join("missing.oga");
        let log = tmp.path().join("invoked.log");
        let player = tmp.path().join("player");
        write_fixture(
            &player,
            &format!("#!/bin/sh\necho \"$1\" > \"{}\"\n", log.display()),
            true,
        );
        let (outcome, child) = start_audio_test_sound(
            &[missing.to_str().expect("utf8")],
            &[player.to_str().expect("utf8")],
        );
        assert!(child.is_none());
        assert_eq!(outcome, TestSoundOutcome::MissingSound);
        assert_eq!(
            outcome.to_json(),
            serde_json::json!({
                "ok": true,
                "played": false,
                "reason": "missing_sound",
            })
        );
        assert!(!log.exists());
    }

    #[test]
    fn unavailable_players_are_distinguished_from_missing_sound() {
        let tmp = TempDir::new().expect("tempdir");
        let sound = tmp.path().join("chime.oga");
        fs::write(&sound, b"fixture").expect("write sound");
        let missing_player_a = tmp.path().join("no-pw-play");
        let missing_player_b = tmp.path().join("no-paplay");
        let (outcome, child) = start_audio_test_sound(
            &[sound.to_str().expect("utf8")],
            &[
                missing_player_a.to_str().expect("utf8"),
                missing_player_b.to_str().expect("utf8"),
            ],
        );
        assert!(child.is_none());
        assert_eq!(outcome, TestSoundOutcome::UnavailablePlayer);
        assert_eq!(
            outcome.to_json(),
            serde_json::json!({
                "ok": true,
                "played": false,
                "reason": "unavailable_player",
            })
        );
    }

    #[test]
    fn non_executable_player_reports_playback_failed() {
        let tmp = TempDir::new().expect("tempdir");
        let sound = tmp.path().join("chime.oga");
        fs::write(&sound, b"fixture").expect("write sound");
        let player = tmp.path().join("pw-play");
        write_fixture(&player, "#!/bin/sh\nexit 0\n", false);
        let (outcome, child) = start_audio_test_sound(
            &[sound.to_str().expect("utf8")],
            &[player.to_str().expect("utf8")],
        );
        assert!(child.is_none());
        match outcome {
            TestSoundOutcome::PlaybackFailed { detail } => {
                assert!(detail.contains("pw-play"), "unexpected detail: {detail}");
            }
            other => panic!("expected PlaybackFailed, got {other:?}"),
        }
    }

    #[test]
    fn failing_player_reports_playback_failed_even_if_fallback_missing() {
        let tmp = TempDir::new().expect("tempdir");
        let sound = tmp.path().join("chime.oga");
        fs::write(&sound, b"fixture").expect("write sound");
        let failing = tmp.path().join("pw-play");
        let missing = tmp.path().join("no-paplay");
        write_fixture(&failing, "#!/bin/sh\nexit 7\n", true);
        let (outcome, child) = start_audio_test_sound(
            &[sound.to_str().expect("utf8")],
            &[
                failing.to_str().expect("utf8"),
                missing.to_str().expect("utf8"),
            ],
        );
        assert!(child.is_none());
        match &outcome {
            TestSoundOutcome::PlaybackFailed { detail } => {
                assert!(detail.contains("7"), "unexpected detail: {detail}");
            }
            other => panic!("expected PlaybackFailed, got {other:?}"),
        }
        let json = outcome.to_json();
        assert_eq!(json["ok"], true);
        assert_eq!(json["played"], false);
        assert_eq!(json["reason"], "playback_failed");
        assert!(json["error"].as_str().is_some_and(|s| s.contains('7')));
    }

    #[test]
    fn working_fallback_player_reports_started_for_fast_exit() {
        let tmp = TempDir::new().expect("tempdir");
        let sound = tmp.path().join("chime.oga");
        fs::write(&sound, b"fixture").expect("write sound");
        let log = tmp.path().join("played.log");
        let failing = tmp.path().join("pw-play");
        let working = tmp.path().join("paplay");
        write_fixture(&failing, "#!/bin/sh\nexit 1\n", true);
        write_fixture(
            &working,
            &format!("#!/bin/sh\nprintf '%s' \"$1\" > \"{}\"\n", log.display()),
            true,
        );
        let working_str = working.to_str().expect("utf8");
        let (outcome, child) = start_audio_test_sound(
            &[sound.to_str().expect("utf8")],
            &[failing.to_str().expect("utf8"), working_str],
        );
        assert!(child.is_none());
        assert_eq!(
            outcome,
            TestSoundOutcome::Started {
                player: working_str.to_owned(),
            }
        );
        assert_eq!(
            fs::read_to_string(&log).expect("read log"),
            sound.to_str().expect("utf8")
        );
    }

    #[test]
    fn running_player_returns_child_handle_after_startup_check() {
        let tmp = TempDir::new().expect("tempdir");
        let sound = tmp.path().join("chime.oga");
        fs::write(&sound, b"fixture").expect("write sound");
        let log = tmp.path().join("started.log");
        let player = tmp.path().join("pw-play");
        write_fixture(
            &player,
            &format!(
                "#!/bin/sh\nprintf '%s' \"$1\" > \"{}\"\nsleep 0.25\n",
                log.display()
            ),
            true,
        );
        let player_str = player.to_str().expect("utf8");
        let (outcome, child) =
            start_audio_test_sound(&[sound.to_str().expect("utf8")], &[player_str]);
        assert_eq!(
            outcome,
            TestSoundOutcome::Started {
                player: player_str.to_owned(),
            }
        );
        let mut child = child.expect("long-running player should return child handle");
        let status = child.wait().expect("wait child");
        assert!(status.success());
        assert_eq!(
            fs::read_to_string(&log).expect("read log"),
            sound.to_str().expect("utf8")
        );
    }

    fn deferred_reply_loop() -> (
        calloop::EventLoop<'static, Vec<DeferredShellReply>>,
        Sender<DeferredShellReply>,
    ) {
        use calloop::EventLoop;
        use calloop::channel::{self, Channel, Event as ChannelEvent};

        let (reply_tx, reply_rx): (Sender<DeferredShellReply>, Channel<DeferredShellReply>) =
            channel::channel();
        let event_loop: EventLoop<'static, Vec<DeferredShellReply>> =
            EventLoop::try_new().expect("create calloop EventLoop");
        event_loop
            .handle()
            .insert_source(reply_rx, |event, _, out| {
                if let ChannelEvent::Msg(reply) = event {
                    out.push(reply);
                }
            })
            .expect("insert reply source");
        (event_loop, reply_tx)
    }

    #[test]
    fn deferred_audio_test_sound_replies_before_child_exits_and_reaps_it() {
        let tmp = TempDir::new().expect("tempdir");
        let sound = tmp.path().join("chime.oga");
        fs::write(&sound, b"fixture").expect("write sound");
        let done = tmp.path().join("done.flag");
        let player = tmp.path().join("pw-play");
        write_fixture(
            &player,
            &format!("#!/bin/sh\nsleep 0.35\n: > \"{}\"\n", done.display()),
            true,
        );

        let hub = ServiceHub::offline();
        let (mut event_loop, reply_tx) = deferred_reply_loop();
        let mut received = Vec::new();
        let sound_str = sound.to_str().expect("utf8").to_owned();
        let player_str = player.to_str().expect("utf8").to_owned();
        let expected_player = player_str.clone();
        let started_at = Instant::now();
        spawn_deferred_audio_test_sound(&hub, reply_tx, 77, move || {
            start_audio_test_sound(&[&sound_str], &[&player_str])
        });
        assert!(
            started_at.elapsed() < Duration::from_millis(50),
            "deferred audio-test-sound must return without blocking the event loop"
        );
        assert!(received.is_empty());

        let deadline = Instant::now() + Duration::from_secs(2);
        while received.is_empty() {
            assert!(Instant::now() < deadline, "timed out waiting for reply");
            event_loop
                .dispatch(Some(Duration::from_millis(10)), &mut received)
                .expect("dispatch calloop");
        }
        assert!(
            !done.exists(),
            "reply should arrive as soon as startup succeeds, before playback finishes"
        );
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].seq, 77);
        assert!(received[0].ok);
        let body: serde_json::Value = serde_json::from_str(&received[0].payload).expect("json");
        assert_eq!(
            body,
            serde_json::json!({
                "ok": true,
                "played": true,
                "player": expected_player,
            })
        );

        while !done.exists() {
            assert!(Instant::now() < deadline, "timed out waiting for child");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn deferred_audio_test_sound_skips_reply_for_fire_and_forget() {
        let tmp = TempDir::new().expect("tempdir");
        let sound = tmp.path().join("chime.oga");
        fs::write(&sound, b"fixture").expect("write sound");
        let fire_log = tmp.path().join("fire.flag");
        let fire_player = tmp.path().join("paplay");
        write_fixture(
            &fire_player,
            &format!("#!/bin/sh\n: > \"{}\"\n", fire_log.display()),
            true,
        );

        let hub = ServiceHub::offline();
        let (mut event_loop, reply_tx) = deferred_reply_loop();
        let mut received = Vec::new();
        let sound_str = sound.to_str().expect("utf8").to_owned();
        let fire_player_str = fire_player.to_str().expect("utf8").to_owned();
        spawn_deferred_audio_test_sound(&hub, reply_tx, 0, move || {
            start_audio_test_sound(&[&sound_str], &[&fire_player_str])
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !fire_log.exists() {
            assert!(Instant::now() < deadline, "timed out waiting for seq=0 run");
            std::thread::sleep(Duration::from_millis(10));
        }
        event_loop
            .dispatch(Some(Duration::from_millis(20)), &mut received)
            .expect("dispatch calloop");
        assert!(
            received.is_empty(),
            "seq=0 must not deliver a deferred reply"
        );
    }
}
