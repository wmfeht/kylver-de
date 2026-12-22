// SPDX-License-Identifier: MIT

//! Real `kylver-shell --locker` process and its manually driven Wayland server.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, OnceLock},
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    LockerPollOutcome, LockerSupervisor, shell_protocol::resolve_shell_binary, state::ClientState,
};
use kylver_core::SessionLockPhase;
use smithay::reexports::wayland_server::{Client, ListeningSocket};

use super::wayland::Server;

pub(super) fn resolve_or_build_shell_binary() -> PathBuf {
    static SHELL_BIN_PATH: OnceLock<PathBuf> = OnceLock::new();
    SHELL_BIN_PATH
        .get_or_init(|| {
            let candidate = resolve_shell_binary(None);
            if candidate.is_file() {
                return candidate;
            }

            let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let mut cmd = Command::new(cargo);
            cmd.arg("build")
                .arg("--manifest-path")
                .arg(&manifest_path)
                .args(["-p", "kylver-shell"]);
            if !cfg!(debug_assertions) {
                cmd.arg("--release");
            }
            let status = cmd
                .status()
                .expect("failed to invoke cargo build -p kylver-shell");
            assert!(
                status.success(),
                "cargo build -p kylver-shell exited with {status}"
            );

            let built = resolve_shell_binary(None);
            assert!(
                built.is_file(),
                "expected built kylver-shell binary at {}",
                built.display()
            );
            built
        })
        .clone()
}

pub(super) struct ShellServer {
    clients: Vec<Client>,
    pub server: Server,
    listener: ListeningSocket,
    name: String,
    env: Vec<(String, String)>,
}

impl ShellServer {
    pub fn new(runtime: &Path, prefix: &str, size: (u32, u32), track_buffers: bool) -> Self {
        let name = format!("{prefix}-{}", std::process::id());
        let listener = ListeningSocket::bind_absolute(runtime.join(&name))
            .expect("bind Wayland listening socket");
        let server = Server::new(&name, size, track_buffers);
        Self {
            clients: Vec::new(),
            server,
            listener,
            name,
            env: vec![(
                "XDG_RUNTIME_DIR".to_owned(),
                runtime.to_string_lossy().into_owned(),
            )],
        }
    }

    pub fn with_wallpaper(home: &Path) -> Self {
        let config = home.join("config");
        let data = home.join("data");
        let state = home.join("state");
        let runtime = home.join("runtime");
        let kylver_cfg = config.join("kylver");
        std::fs::create_dir_all(&kylver_cfg).expect("mkdir config/kylver");
        std::fs::create_dir_all(&data).expect("mkdir data");
        std::fs::create_dir_all(&state).expect("mkdir state");
        std::fs::create_dir_all(&runtime).expect("mkdir runtime");
        seed_wallpaper(&kylver_cfg);

        let mut shell = Self::new(&runtime, "kylver-locker-4k-e2e", (3840, 2160), false);
        for (name, path) in [
            ("XDG_CONFIG_HOME", config.as_path()),
            ("XDG_DATA_HOME", &data),
            ("XDG_STATE_HOME", &state),
            ("XDG_DATA_DIRS", &data),
            ("HOME", home),
        ] {
            shell
                .env
                .push((name.to_owned(), path.to_string_lossy().into_owned()));
        }
        shell
    }

    pub fn poll(&mut self, supervisor: &mut LockerSupervisor, now: Instant) -> LockerPollOutcome {
        supervisor.poll(&mut self.server.state, &self.name, &self.env, now)
    }

    fn dispatch_and_present(&mut self) {
        let Server { display, state, .. } = &mut self.server;
        while let Some(stream) = self.listener.accept().expect("accept locker client") {
            let client = display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))
                .expect("insert locker client");
            self.clients.push(client);
        }
        display.dispatch_clients(state).expect("dispatch");
        let _ = state.poll_session_lock();
        if state.core.is_locked() {
            let _ = state.mark_all_outputs_locked_frame_presented();
        }
    }

    pub fn wait_for_secure_lock(&mut self, supervisor: &mut LockerSupervisor, message: &str) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline && !self.server.state.is_session_lock_secure() {
            self.dispatch_and_present();
            self.server.state.ack_headless_shell_frames();
            let _ = self.poll(supervisor, Instant::now());
            self.server.display.flush_clients().expect("flush");
            thread::sleep(Duration::from_millis(10));
        }
        let state = &self.server.state;
        assert!(
            state.is_session_lock_secure(),
            "{message} (phase={:?})",
            state.core.session_lock_phase()
        );
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);
    }

    fn crashed(&self) -> bool {
        self.server.state.core.session_lock_phase() == SessionLockPhase::LockedCrashed
            && !self.server.state.is_session_lock_secure()
    }

    pub fn wait_for_retry(&mut self, supervisor: &mut LockerSupervisor) -> Instant {
        let mut saw_crashed_retry = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut retry_scheduled_at = Instant::now();
        while Instant::now() < deadline {
            self.server
                .display
                .dispatch_clients(&mut self.server.state)
                .expect("dispatch EOF");
            let _ = self.server.state.poll_session_lock();
            let now = Instant::now();
            let outcome = self.poll(supervisor, now);
            if let LockerPollOutcome::ScheduledRetry { attempt, backoff } = outcome {
                assert_eq!(attempt, 1);
                assert_eq!(backoff, Duration::from_millis(200));
                retry_scheduled_at = now;
                saw_crashed_retry = true;
            }
            if saw_crashed_retry && self.crashed() {
                break;
            }
            self.server.display.flush_clients().expect("flush");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            saw_crashed_retry && self.crashed(),
            "LockerSupervisor must detect killed locker, enter LockedCrashed, and schedule 200ms retry (phase={:?}, saw_retry={saw_crashed_retry})",
            self.server.state.core.session_lock_phase()
        );
        retry_scheduled_at
    }

    pub fn wait_for_pointer_burst(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline {
            self.dispatch_and_present();
            let Server { display, state, .. } = &mut self.server;
            display.flush_clients().expect("flush");
            if state.is_session_lock_secure() {
                // Let Locked, pointer Enter and keyboard Enter round-trip before VSync.
                thread::sleep(Duration::from_millis(80));
                display.dispatch_clients(state).expect("dispatch burst");
                let _ = state.poll_session_lock();
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            self.server.state.is_session_lock_secure(),
            "kylver-shell --locker must secure lock surface within timeout"
        );
    }

    pub fn wait_for_shm_fallback(&mut self, supervisor: &mut LockerSupervisor) {
        let mut saw_initial_rune_commit = false;
        let mut recovered_to_shm = false;
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            self.dispatch_and_present();
            // Intentionally withhold both headless acknowledgements and frame_done.
            let _ = self.poll(supervisor, Instant::now());
            self.server.display.flush_clients().expect("flush");

            let state = &self.server.state;
            let has_rune_surface = state.rune_surfaces.surfaces().next().is_some();
            if has_rune_surface
                && state
                    .rune_surfaces
                    .surfaces()
                    .any(|rec| rec.pending_commit.is_some())
            {
                saw_initial_rune_commit = true;
            }
            let rune_destroyed = saw_initial_rune_commit && !has_rune_surface;
            if rune_destroyed && state.is_session_lock_secure() {
                recovered_to_shm = true;
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert!(
            saw_initial_rune_commit,
            "locker should initially attempt a kylver_rune_surface_v1 commit"
        );
        assert!(
            recovered_to_shm,
            "locker must recover from unacknowledged Rune frame_done by destroying kylver_rune_surface_v1 and committing a wl_shm lock buffer"
        );
        assert!(self.server.state.is_session_lock_secure());
        assert_eq!(
            self.server.state.core.session_lock_phase(),
            SessionLockPhase::Locked
        );
    }
}

fn seed_wallpaper(kylver_cfg: &Path) {
    let wall_path = kylver_cfg.join("still-4k.png");
    let wall_img = image::ImageBuffer::from_fn(640, 360, |x, y| {
        image::Rgba([((x * 255) / 640) as u8, ((y * 255) / 360) as u8, 170, 255])
    });
    wall_img.save(&wall_path).expect("save still wallpaper png");
    let escaped_wall = wall_path.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        kylver_cfg.join("theme.toml"),
        format!("wallpaper = \"{escaped_wall}\"\n"),
    )
    .expect("write theme.toml");
    std::fs::write(
        kylver_cfg.join("shell.toml"),
        "[lock]\nblur_wallpaper = true\n",
    )
    .expect("write shell.toml");
}
