// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use kylver_services::{MediaService, MediaSnapshot};
use tokio::runtime::{Builder, Runtime};
use tokio::task::JoinHandle;

use super::{LockMediaCommand, LockMediaExecutor, LockMediaInfo, NativeSessionLocker};

const MEDIA_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(200);

pub(super) type MediaWaker = Arc<dyn Fn() + Send + Sync>;

pub(super) struct LockerMediaHandle {
    enabled: bool,
    state: Mutex<Option<LockMediaInfo>>,
    executor: Mutex<Option<LockMediaExecutor>>,
    waker: Mutex<Option<MediaWaker>>,
}

impl LockerMediaHandle {
    pub(super) fn new(enabled: bool, initial: Option<LockMediaInfo>) -> Arc<Self> {
        let state = if enabled { initial } else { None };
        Arc::new(Self {
            enabled,
            state: Mutex::new(state),
            executor: Mutex::new(None),
            waker: Mutex::new(None),
        })
    }

    pub(super) fn current(&self) -> Option<LockMediaInfo> {
        if !self.enabled {
            return None;
        }
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn set(&self, media: Option<LockMediaInfo>) {
        let next = if self.enabled { media } else { None };
        let changed = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard == next {
                false
            } else {
                *guard = next;
                true
            }
        };
        if changed {
            let waker = self
                .waker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(wake) = waker {
                wake();
            }
        }
    }

    pub(super) fn set_executor(&self, executor: LockMediaExecutor) {
        *self
            .executor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(executor);
    }

    fn clear_executor(&self) {
        let retired = self
            .executor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(retired);
    }

    pub(super) fn dispatch(&self, command: LockMediaCommand) {
        let Some(media) = self.current() else {
            return;
        };
        if !media.allows(command) {
            return;
        }
        let executor = self
            .executor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(exec) = executor {
            exec(command);
        }
    }

    pub(super) fn set_waker(&self, waker: Option<MediaWaker>) {
        *self
            .waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = waker;
    }
}

pub struct LockerMediaRuntime {
    media: Weak<LockerMediaHandle>,
    running: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
    runtime: Option<Runtime>,
}

impl Drop for LockerMediaRuntime {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(media) = self.media.upgrade() {
            media.clear_executor();
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(MEDIA_SHUTDOWN_TIMEOUT);
        }
    }
}

#[must_use]
pub fn command_allowed_for_snapshot(snapshot: &MediaSnapshot, command: LockMediaCommand) -> bool {
    snapshot
        .active
        .as_ref()
        .is_some_and(|player| LockMediaInfo::from_mpris_player(player).allows(command))
}

async fn execute_media_command(media: &MediaService, command: LockMediaCommand) {
    let snap = media.snapshot();
    let Some(active) = snap.active.as_ref() else {
        return;
    };
    if !LockMediaInfo::from_mpris_player(active).allows(command) {
        return;
    }
    let bus_name = active.bus_name.as_str();
    let res = match command {
        LockMediaCommand::Previous => media.previous_on(bus_name).await,
        LockMediaCommand::PlayPause => media.play_pause_on(bus_name).await,
        LockMediaCommand::Next => media.next_on(bus_name).await,
    };
    if let Err(err) = res {
        tracing::debug!(?command, error = %err, "locker MPRIS command failed");
    }
}

fn spawn_media_executor(
    handle: tokio::runtime::Handle,
    service: MediaService,
) -> LockMediaExecutor {
    Arc::new(move |command| {
        let svc = service.clone();
        drop(handle.spawn(async move {
            execute_media_command(&svc, command).await;
        }));
    })
}

impl NativeSessionLocker {
    #[must_use]
    pub fn with_media_executor(self, media_executor: LockMediaExecutor) -> Self {
        self.media.set_executor(media_executor);
        self
    }

    #[must_use]
    pub fn current_media(&self) -> Option<LockMediaInfo> {
        self.media.current()
    }

    pub fn set_media(&self, media: Option<LockMediaInfo>) {
        self.media.set(media);
    }

    #[must_use]
    pub fn with_live_media(self, enabled: bool) -> (Self, Option<LockerMediaRuntime>) {
        if !enabled || !self.config.lock_config.show_media_widget {
            return (self, None);
        }
        let service = MediaService::offline();
        self.start_live_media_service(service)
    }

    fn start_live_media_service(self, service: MediaService) -> (Self, Option<LockerMediaRuntime>) {
        if !self.config.lock_config.show_media_widget {
            return (self, None);
        }
        let runtime = match Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("locker-mpris")
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                tracing::warn!(error = %err, "failed to start locker MPRIS runtime");
                return (self, None);
            }
        };
        let running = Arc::new(AtomicBool::new(true));
        let handle = runtime.handle().clone();
        let media_for_updates = Arc::downgrade(&self.media);
        let task = service.start(&handle, Arc::clone(&running), move |snap| {
            if let Some(media) = media_for_updates.upgrade() {
                media.set(LockMediaInfo::from_snapshot(&snap));
            }
        });
        let executor = spawn_media_executor(handle, service);
        let guard = LockerMediaRuntime {
            media: Arc::downgrade(&self.media),
            running,
            task: Some(task),
            runtime: Some(runtime),
        };
        (self.with_media_executor(executor), Some(guard))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_lock::{LockRuntimeConfig, LockSurfaceState};
    use kylver_services::{LockConfig, MockPamAuthenticator, MprisPlayer, PlaybackStatus};

    fn sample_mpris_player(playing: bool) -> MprisPlayer {
        MprisPlayer {
            bus_name: "org.mpris.MediaPlayer2.spotify".to_owned(),
            key: "spotify".to_owned(),
            identity: "Spotify".to_owned(),
            desktop_entry: Some("spotify".to_owned()),
            owner_pid: None,
            playback_status: if playing {
                PlaybackStatus::Playing
            } else {
                PlaybackStatus::Paused
            },
            title: "Midnight City".to_owned(),
            artist: "M83".to_owned(),
            album: "Hurry Up, We're Dreaming".to_owned(),
            art_url: None,
            track_id: None,
            length_us: None,
            position_us: None,
            position_updated_at_ms: None,
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_seek: false,
            can_control: true,
            is_proxy: false,
            has_active_audio_stream: true,
        }
    }

    #[test]
    fn lock_media_info_respects_mpris_capabilities_and_metadata() {
        let mut player = sample_mpris_player(true);
        let snap = MediaSnapshot {
            available: true,
            active_key: Some(player.key.clone()),
            active: Some(player.clone()),
            players: vec![player.clone()],
        };
        let info = LockMediaInfo::from_snapshot(&snap).expect("media info from active player");
        assert!(info.allows(LockMediaCommand::Previous));
        assert!(info.allows(LockMediaCommand::PlayPause));
        assert!(info.allows(LockMediaCommand::Next));
        assert!(command_allowed_for_snapshot(
            &snap,
            LockMediaCommand::PlayPause
        ));

        player.can_pause = false;
        player.can_go_previous = false;
        let restricted = LockMediaInfo::from_mpris_player(&player);
        assert!(!restricted.allows(LockMediaCommand::Previous));
        assert!(!restricted.allows(LockMediaCommand::PlayPause));
        assert!(restricted.allows(LockMediaCommand::Next));

        player.playback_status = PlaybackStatus::Paused;
        assert!(LockMediaInfo::from_mpris_player(&player).allows(LockMediaCommand::PlayPause));
        player.can_play = false;
        assert!(!LockMediaInfo::from_mpris_player(&player).allows(LockMediaCommand::PlayPause));

        player.can_control = false;
        player.can_play = true;
        player.can_pause = true;
        player.can_go_previous = true;
        player.can_go_next = true;
        let locked_out = LockMediaInfo::from_mpris_player(&player);
        assert!(!locked_out.allows(LockMediaCommand::Previous));
        assert!(!locked_out.allows(LockMediaCommand::PlayPause));
        assert!(!locked_out.allows(LockMediaCommand::Next));

        let empty_meta = MprisPlayer {
            title: String::new(),
            artist: String::new(),
            ..sample_mpris_player(true)
        };
        let empty_snap = MediaSnapshot {
            available: true,
            active_key: Some(empty_meta.key.clone()),
            active: Some(empty_meta),
            players: Vec::new(),
        };
        assert!(LockMediaInfo::from_snapshot(&empty_snap).is_none());

        let legacy: LockMediaInfo =
            serde_json::from_str(r#"{"title":"Track","artist":"Artist","playing":true}"#)
                .expect("legacy LockMediaInfo json deserializes");
        assert!(!legacy.can_previous());
        assert!(!legacy.can_toggle_playback());
        assert!(!legacy.can_next());
    }

    #[test]
    fn native_locker_media_state_respects_show_media_widget() {
        let sample_media = LockMediaInfo::from_mpris_player(&sample_mpris_player(true));

        let disabled_cfg = LockRuntimeConfig {
            lock_config: LockConfig {
                show_media_widget: false,
                ..LockConfig::default()
            },
            media: Some(sample_media.clone()),
            ..LockRuntimeConfig::default()
        };
        let (disabled_locker, disabled_rt) = NativeSessionLocker::with_authenticator(
            Arc::new(MockPamAuthenticator::accepting("pw")),
            disabled_cfg.clone(),
        )
        .with_live_media(true);
        assert!(disabled_rt.is_none());
        assert!(disabled_locker.current_media().is_none());
        disabled_locker.set_media(Some(sample_media.clone()));
        assert!(disabled_locker.current_media().is_none());
        let disabled_state =
            LockSurfaceState::new(1, "eDP-1".to_owned(), 1280, 720, true, &disabled_cfg, None);
        assert!(disabled_state.media.is_none());

        let enabled_cfg = LockRuntimeConfig {
            lock_config: LockConfig {
                show_media_widget: true,
                ..LockConfig::default()
            },
            ..LockRuntimeConfig::default()
        };
        let (enabled_locker, offline_rt) = NativeSessionLocker::with_authenticator(
            Arc::new(MockPamAuthenticator::accepting("pw")),
            enabled_cfg,
        )
        .with_live_media(false);
        assert!(offline_rt.is_none());
        assert!(enabled_locker.current_media().is_none());
        enabled_locker.set_media(Some(sample_media.clone()));
        assert_eq!(enabled_locker.current_media(), Some(sample_media));
        enabled_locker.set_media(None);
        assert!(enabled_locker.current_media().is_none());
    }

    #[test]
    fn media_handle_dispatch_checks_live_capabilities() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let handle = LockerMediaHandle::new(true, None);
        handle.set_executor(Arc::new(move |cmd| {
            sink.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(cmd);
        }));

        handle.dispatch(LockMediaCommand::PlayPause);
        assert!(
            seen.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
        );

        let mut player = sample_mpris_player(true);
        player.can_go_previous = false;
        handle.set(Some(LockMediaInfo::from_mpris_player(&player)));
        handle.dispatch(LockMediaCommand::Previous);
        handle.dispatch(LockMediaCommand::PlayPause);
        handle.dispatch(LockMediaCommand::Next);
        assert_eq!(
            *seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![LockMediaCommand::PlayPause, LockMediaCommand::Next]
        );
    }

    #[test]
    fn live_media_service_updates_via_weak_and_releases_on_drop() {
        let cfg = LockRuntimeConfig {
            lock_config: LockConfig {
                show_media_widget: true,
                ..LockConfig::default()
            },
            ..LockRuntimeConfig::default()
        };
        let service = MediaService::offline();
        let (locker, media_rt) = NativeSessionLocker::with_authenticator(
            Arc::new(MockPamAuthenticator::accepting("pw")),
            cfg.clone(),
        )
        .start_live_media_service(service.clone());
        let media_rt = media_rt.expect("live media runtime started");
        let media_weak = Arc::downgrade(&locker.media);

        let first = sample_mpris_player(true);
        let second = MprisPlayer {
            bus_name: "org.mpris.MediaPlayer2.mpv".to_owned(),
            key: "mpv".to_owned(),
            identity: "mpv".to_owned(),
            title: "Starlight".to_owned(),
            artist: "Muse".to_owned(),
            ..sample_mpris_player(false)
        };
        service.set_players(vec![first.clone(), second.clone()], true);
        let _ = service.source_next();
        assert_eq!(
            locker.current_media(),
            Some(LockMediaInfo::from_mpris_player(&second))
        );
        let _ = service.source_previous();
        assert_eq!(
            locker.current_media(),
            Some(LockMediaInfo::from_mpris_player(&first))
        );

        drop(service);
        drop(locker);
        assert_eq!(media_weak.strong_count(), 0);
        drop(media_rt);

        let service2 = MediaService::offline();
        let (locker2, media_rt2) = NativeSessionLocker::with_authenticator(
            Arc::new(MockPamAuthenticator::accepting("pw")),
            cfg,
        )
        .start_live_media_service(service2.clone());
        let media_rt2 = media_rt2.expect("second live media runtime started");
        let media_weak2 = Arc::downgrade(&locker2.media);
        assert!(
            locker2
                .media
                .executor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some()
        );

        drop(media_rt2);
        assert!(
            locker2
                .media
                .executor
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none()
        );
        drop(service2);
        drop(locker2);
        assert_eq!(media_weak2.strong_count(), 0);
    }
}
