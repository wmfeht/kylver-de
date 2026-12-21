// SPDX-License-Identifier: MIT

//! Audio settings, optimistic offline updates and bounded test-sound playback.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use calloop::channel::Sender;
use kylver_services::ServiceHub;
use kylver_services::pipewire::volume_to_percent;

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
    pub(super) fn dispatch_deferred_audio_test_sound(&self, route: CommandRoute<'_>) {
        if !self.hub.pipewire().is_live() {
            self.finish_shell_command_reply(route, Ok(TestSoundOutcome::Offline.to_json()));
            return;
        }
        let Some(reply_tx) = self.sync_reply_tx.clone() else {
            return;
        };
        #[cfg(test)]
        let override_candidates = self.audio_test_sound_override.clone();
        spawn_deferred_audio_test_sound(&self.hub, reply_tx, route.seq, move || {
            #[cfg(test)]
            {
                start_configured_audio_test_sound(override_candidates)
            }
            #[cfg(not(test))]
            {
                start_audio_test_sound(CANDIDATE_SOUNDS, CANDIDATE_PLAYERS)
            }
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
            "audio-status" => serde_json::to_value(self.hub.pipewire().snapshot())
                .map_err(|err| format!("failed to serialize audio snapshot: {err}")),

            "audio-set-default-sink" | "audio-set-default-source" => {
                self.set_default_device(request, live)
            }
            "audio-set-volume" | "audio-set-stream-volume" => self.set_volume(request, live),
            "audio-set-muted" | "audio-set-stream-muted" => self.set_muted(request, live),
            "audio-test-sound" => {
                let outcome = if live {
                    play_audio_test_sound_detached(&self.hub)
                } else {
                    TestSoundOutcome::Offline
                };
                Ok(outcome.to_json())
            }
            other => Err(format!("unknown settings command `{other}`")),
        }
    }

    fn set_default_device(&self, request: SettingsRequest<'_>, live: bool) -> CommandResult {
        let SettingsRequest { action, args } = request;
        let id = parse_u32_arg(args.first(), &format!("{action} requires [id]"))?;
        let sink = action == "audio-set-default-sink";
        if !live {
            self.set_offline_default(id, sink);
        } else if sink {
            self.block_on_settings_future(action, self.hub.pipewire().set_default_sink(id))?
                .map_err(|err| err.to_string())?;
        } else {
            self.block_on_settings_future(action, self.hub.pipewire().set_default_source(id))?
                .map_err(|err| err.to_string())?;
        }
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({ "ok": true, "id": id }))
    }

    fn set_offline_default(&self, id: u32, sink: bool) {
        let mut snap = self.hub.pipewire().snapshot();
        if sink {
            snap.default_sink_id = Some(id);
            for sink in &mut snap.sinks {
                sink.is_default = sink.id == id;
            }
        } else {
            snap.default_source_id = Some(id);
            for src in &mut snap.sources {
                src.is_default = src.id == id;
            }
        }
        self.hub.pipewire().set_snapshot(snap);
    }

    fn set_volume(&self, request: SettingsRequest<'_>, live: bool) -> CommandResult {
        let SettingsRequest { action, args } = request;
        let id = parse_u32_arg(args.first(), &format!("{action} requires [id, volume]"))?;
        let volume = parse_volume_arg(args.get(1), action)?;
        if live {
            let service = self.hub.pipewire();
            if action == "audio-set-volume" {
                self.block_on_settings_future(action, service.set_volume(id, volume))?
            } else {
                self.block_on_settings_future(action, service.set_stream_volume(id, volume))?
            }
            .map_err(|err| err.to_string())?;
        } else {
            apply_offline_pipewire_volume(&self.hub, id, volume);
        }
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({ "ok": true, "id": id, "volume": volume }))
    }

    fn set_muted(&self, request: SettingsRequest<'_>, live: bool) -> CommandResult {
        let SettingsRequest { action, args } = request;
        let id = parse_u32_arg(args.first(), &format!("{action} requires [id, bool]"))?;
        let muted = parse_bool_arg(args.get(1).map(String::as_str))
            .ok_or_else(|| format!("{action} requires [id, \"true\"|\"false\"]"))?;
        let service = self.hub.pipewire();
        match (live, action) {
            (false, _) => apply_offline_pipewire_mute(&self.hub, id, muted),
            (true, "audio-set-muted") => {
                self.block_on_settings_future(action, service.set_muted(id, muted))?
                    .map_err(|err| err.to_string())?;
            }
            (true, _) => {
                self.block_on_settings_future(action, service.set_stream_muted(id, muted))?
                    .map_err(|err| err.to_string())?;
            }
        }
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({ "ok": true, "id": id, "muted": muted }))
    }
}

fn apply_offline_pipewire_volume(hub: &ServiceHub, id: u32, volume: f64) {
    let pct = volume_to_percent(volume);
    let mut snap = hub.pipewire().snapshot();
    for sink in snap.sinks.iter_mut().filter(|item| item.id == id) {
        sink.volume = volume;
        sink.volume_pct = pct;
    }
    for src in snap.sources.iter_mut().filter(|item| item.id == id) {
        src.volume = volume;
        src.volume_pct = pct;
    }
    for stream in snap.streams.iter_mut().filter(|item| item.id == id) {
        stream.volume = volume;
        stream.volume_pct = pct;
    }
    hub.pipewire().set_snapshot(snap);
}

fn apply_offline_pipewire_mute(hub: &ServiceHub, id: u32, muted: bool) {
    let mut snap = hub.pipewire().snapshot();
    for sink in snap.sinks.iter_mut().filter(|item| item.id == id) {
        sink.muted = muted;
    }
    for src in snap.sources.iter_mut().filter(|item| item.id == id) {
        src.muted = muted;
    }
    for stream in snap.streams.iter_mut().filter(|item| item.id == id) {
        stream.muted = muted;
    }
    hub.pipewire().set_snapshot(snap);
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

fn play_audio_test_sound_detached(hub: &ServiceHub) -> TestSoundOutcome {
    let (outcome, running) = start_audio_test_sound(CANDIDATE_SOUNDS, CANDIDATE_PLAYERS);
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

fn start_audio_test_sound(
    sound_candidates: &[&str],
    player_candidates: &[&str],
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
        match try_start_player(program, sound_path) {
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

fn try_start_player(program: &str, sound_path: &Path) -> PlayerStart {
    let mut cmd = Command::new(program);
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
