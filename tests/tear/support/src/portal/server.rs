// SPDX-License-Identifier: MIT

use std::io::ErrorKind;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kylver_compositor::ipc::IpcServer;
use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::Size;
use kylver_protocol::ipc::{ControlRequest, ControlResponse, send_request};
use kylver_tokens::{SemanticTokens, ThemeStore};
use smithay::reexports::wayland_server::Display;

use crate::repo_path;
use crate::wayland::build_display;

const SERVER_SIZE: Size = Size::new(1280, 720);
const POLL_INTERVAL: Duration = Duration::from_millis(2);
const IPC_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub enum ServerConfig {
    #[default]
    Default,
    IsolatedTheme,
    Workflows,
    WorkflowsWithIpc {
        keybinds_path: PathBuf,
        settings_sock_path: PathBuf,
    },
}

impl ServerConfig {
    fn build_state(&self, label: &str) -> Result<(Display<KylverState>, KylverState), String> {
        let (keybinds, settings) = match self {
            Self::Default => return build_state(label, ThemeStore::load_default()),
            Self::IsolatedTheme => {
                let store =
                    ThemeStore::load_from_paths_full(None, None, Vec::new(), None, Vec::new());
                return build_state(label, store);
            }
            Self::Workflows => (None, None),
            Self::WorkflowsWithIpc {
                keybinds_path,
                settings_sock_path,
            } => (
                Some(keybinds_path.clone()),
                Some(settings_sock_path.clone()),
            ),
        };
        let workflows_dir = repo_path("workflows");
        build_display(|handle| {
            KylverState::new_with_config_paths(
                handle,
                label.to_owned(),
                SERVER_SIZE,
                false,
                None,
                Some(workflows_dir.as_path()),
                None,
                ThemeStore::new(SemanticTokens::dark_default()),
                keybinds,
                settings,
            )
        })
        .map_err(|e| e.message)
    }

    fn bind_ipc(&self, socket_path: &Path) -> Result<Option<IpcChannel>, String> {
        match self {
            Self::WorkflowsWithIpc { .. } => {
                IpcChannel::bind(socket_path.with_extension("ctl.sock")).map(Some)
            }
            _ => Ok(None),
        }
    }
}

fn build_state(
    label: &str,
    store: ThemeStore,
) -> Result<(Display<KylverState>, KylverState), String> {
    build_display(|handle| {
        KylverState::new_with_theme_store(
            handle,
            label.to_owned(),
            SERVER_SIZE,
            false,
            None,
            None,
            None,
            store,
        )
    })
    .map_err(|e| e.message)
}

fn bind_listener(socket_path: &Path) -> Result<UnixListener, String> {
    let _ = std::fs::remove_file(socket_path);
    let listener = UnixListener::bind(socket_path)
        .map_err(|e| format!("bind {} failed: {e}", socket_path.display()))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking failed: {e}"))?;
    Ok(listener)
}

struct IpcChannel {
    server: IpcServer,
    path: PathBuf,
}

impl IpcChannel {
    fn bind(path: PathBuf) -> Result<Self, String> {
        let _ = std::fs::remove_file(&path);
        let server =
            IpcServer::bind(path.clone()).map_err(|e| format!("IpcServer::bind failed: {e}"))?;
        Ok(Self { server, path })
    }
}

impl Drop for IpcChannel {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub struct CompositorServer {
    pub display: Display<KylverState>,
    pub state: KylverState,
    ipc: Option<IpcChannel>,
    listener: UnixListener,
    pub socket_path: PathBuf,
    config: Option<ServerConfig>,
}

impl CompositorServer {
    pub fn start(socket_path: PathBuf, label: &str) -> Result<Self, String> {
        Self::start_with(socket_path, label, ServerConfig::Default)
    }

    pub fn start_with_workflows(socket_path: PathBuf, label: &str) -> Result<Self, String> {
        Self::start_with(socket_path, label, ServerConfig::Workflows)
    }

    pub fn start_with_ipc(
        socket_path: PathBuf,
        keybinds_path: PathBuf,
        settings_sock_path: PathBuf,
        label: &str,
    ) -> Result<Self, String> {
        let config = ServerConfig::WorkflowsWithIpc {
            keybinds_path,
            settings_sock_path,
        };
        Self::start_with(socket_path, label, config)
    }

    pub fn start_with_default_theme(socket_path: PathBuf, label: &str) -> Result<Self, String> {
        Self::start_with(socket_path, label, ServerConfig::IsolatedTheme)
    }

    pub fn start_with_theme_store(
        socket_path: PathBuf,
        label: &str,
        store: ThemeStore,
    ) -> Result<Self, String> {
        let listener = bind_listener(&socket_path)?;
        let built = build_state(label, store)?;
        Ok(Self::assemble(built, None, listener, socket_path, None))
    }

    pub fn start_with(
        socket_path: PathBuf,
        label: &str,
        config: ServerConfig,
    ) -> Result<Self, String> {
        let listener = bind_listener(&socket_path)?;
        let ipc = config.bind_ipc(&socket_path)?;
        let built = config.build_state(label)?;
        Ok(Self::assemble(
            built,
            ipc,
            listener,
            socket_path,
            Some(config),
        ))
    }

    fn assemble(
        (display, mut state): (Display<KylverState>, KylverState),
        ipc: Option<IpcChannel>,
        listener: UnixListener,
        socket_path: PathBuf,
        config: Option<ServerConfig>,
    ) -> Self {
        state.headless_mode = true;
        Self {
            display,
            state,
            ipc,
            listener,
            socket_path,
            config,
        }
    }

    pub fn restart_in_place(&mut self, label: &str) -> Result<(), String> {
        let sock = self.socket_path.clone();
        let config = self
            .config
            .clone()
            .ok_or("cannot restart a compositor server built from a custom ThemeStore")?;
        let placeholder = Self::start_with(
            sock.with_extension("restarting.sock"),
            label,
            config.clone(),
        )?;
        // Drop the old server (and its UnixListener + Display) before rebinding `sock`.
        drop(std::mem::replace(self, placeholder));
        *self = Self::start_with(sock, label, config)?;
        Ok(())
    }

    pub fn send_ipc(&mut self, request: &ControlRequest) -> Result<ControlResponse, String> {
        let ipc = self
            .ipc
            .as_mut()
            .ok_or("compositor server started without IPC")?;
        let path = ipc.path.clone();
        let (display, state) = (&mut self.display, &mut self.state);
        std::thread::scope(|scope| {
            let handle = scope.spawn(move || send_request(&path, request));
            let deadline = Instant::now() + IPC_TIMEOUT;
            while !handle.is_finished() {
                ipc.server.poll(state);
                let _ = display.flush_clients();
                if Instant::now() >= deadline {
                    return Err("IPC request timed out".to_owned());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            ipc.server.poll(state);
            handle
                .join()
                .map_err(|_| "IPC client thread panicked".to_owned())?
                .map_err(|e| format!("IPC send_request failed: {e}"))
        })
    }

    fn accept_clients(&mut self) -> Result<(), String> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    self.display
                        .handle()
                        .insert_client(stream, Arc::new(ClientState::trusted_portal()))
                        .map_err(|e| format!("insert_client failed: {e}"))?;
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(err) => return Err(format!("accept failed: {err}")),
            }
        }
    }

    pub fn pump_once(&mut self) -> Result<(), String> {
        self.accept_clients()?;
        if let Some(ipc) = self.ipc.as_mut() {
            ipc.server.poll(&mut self.state);
        }
        self.display
            .dispatch_clients(&mut self.state)
            .map_err(|e| format!("dispatch_clients failed: {e}"))?;
        let _ = self.state.poll_portal_wallpaper_requests();
        self.display
            .flush_clients()
            .map_err(|e| format!("flush_clients failed: {e}"))
    }

    pub fn pump_until(
        &mut self,
        timeout: Duration,
        mut pred: impl FnMut(&Self) -> bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump_once()?;
            if pred(self) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("timed out pumping compositor server".to_owned());
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    pub fn pump_ms(&mut self, dur: Duration) -> Result<(), String> {
        let deadline = Instant::now() + dur;
        while Instant::now() < deadline {
            self.pump_once()?;
            std::thread::sleep(POLL_INTERVAL);
        }
        self.pump_once()
    }
}

impl Drop for CompositorServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}
