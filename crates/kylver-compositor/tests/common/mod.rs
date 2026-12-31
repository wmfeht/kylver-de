// SPDX-License-Identifier: MIT

use std::fs;
use std::path::{Path, PathBuf};

use kylver_compositor::{
    BackendKind, CompositorConfig, FrameSchedulingMode, ShellOwnershipMode, state::KylverState,
};
use kylver_core::Size;
use kylver_tokens::ThemeStore;
use smithay::reexports::wayland_server::DisplayHandle;
use tempfile::TempDir;

pub const TEST_LAYOUT_ID: &str = "kylver.master";

pub const TEST_THEME_TOML: &str = "\
preset = \"default\"

[space]
inner_gap = 10
outer_gap = 12
";

pub const TEST_KEYBINDS_TOML: &str = "\
[bindings]
window_close = \"Mod+W\"
window_focus_next = \"Mod+BackSpace\"
window_focus_left = \"Mod+Left\"
window_focus_right = \"Mod+Right\"
window_resize_width_up = \"Mod+Equal\"
window_toggle_float = \"Mod+T\"
workspace_up = \"Mod+Prior\"
workspace_down = \"Mod+Next\"
overview_toggle = \"Mod+O\"
launcher_toggle = \"Mod+Space\"
capture_screenshot = \"Print\"
bar_toggle = \"Mod+Shift+B\"
power_menu = \"Mod+Shift+P\"
keybinds_cheatsheet = \"Mod+Slash\"
";

pub fn repo_layouts_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts")
}

pub fn repo_workflows_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows")
}

pub fn write_explicit_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir for explicit test config");
    }
    fs::write(path, contents).expect("write explicit test config file");
}

pub struct TestConfig {
    _tmp: Option<TempDir>,
    theme_path: PathBuf,
    keybinds_path: PathBuf,
    settings_socket_path: PathBuf,
    layouts_dir: PathBuf,
    workflows_dir: PathBuf,
    active_layout: String,
    track_renderer_buffers: bool,
    socket_name: Option<String>,
    control_socket: Option<PathBuf>,
}

#[expect(
    dead_code,
    reason = "shared test helper module used selectively by each integration test binary"
)]
impl TestConfig {
    pub fn new() -> Self {
        let tmp = TempDir::new().expect("create temp dir for explicit test config");
        let root = tmp.path().to_path_buf();
        Self::build(Some(tmp), &root)
    }

    pub fn in_dir(root: &Path) -> Self {
        Self::build(None, root)
    }

    fn build(tmp: Option<TempDir>, root: &Path) -> Self {
        let theme_path = root.join("theme.toml");
        let keybinds_path = root.join("keybinds.toml");
        let settings_socket_path = root.join("kylver-settings.sock");
        write_explicit_file(&theme_path, TEST_THEME_TOML);
        write_explicit_file(&keybinds_path, TEST_KEYBINDS_TOML);
        Self {
            _tmp: tmp,
            theme_path,
            keybinds_path,
            settings_socket_path,
            layouts_dir: repo_layouts_dir(),
            workflows_dir: repo_workflows_dir(),
            active_layout: TEST_LAYOUT_ID.to_owned(),
            track_renderer_buffers: false,
            socket_name: None,
            control_socket: None,
        }
    }

    pub fn with_layout(mut self, layout: &str) -> Self {
        self.active_layout = layout.to_owned();
        self
    }

    pub fn with_layouts_dir(mut self, dir: PathBuf) -> Self {
        self.layouts_dir = dir;
        self
    }

    pub fn with_renderer_buffers(mut self, track: bool) -> Self {
        self.track_renderer_buffers = track;
        self
    }

    pub fn with_keybinds_toml(self, toml: &str) -> Self {
        write_explicit_file(&self.keybinds_path, toml);
        self
    }

    pub fn with_keybinds_path(mut self, path: PathBuf, toml: &str) -> Self {
        write_explicit_file(&path, toml);
        self.keybinds_path = path;
        self
    }

    pub fn with_theme_path(mut self, path: PathBuf, toml: &str) -> Self {
        write_explicit_file(&path, toml);
        self.theme_path = path;
        self
    }

    pub fn with_socket_path(mut self, path: &Path) -> Self {
        self.socket_name = Some(path.to_string_lossy().into_owned());
        self
    }

    pub fn with_control_socket(mut self, path: PathBuf) -> Self {
        self.control_socket = Some(path);
        self
    }

    pub fn with_settings_socket(mut self, path: PathBuf) -> Self {
        self.settings_socket_path = path;
        self
    }

    pub fn compositor_config(&self, size: Size) -> CompositorConfig {
        CompositorConfig {
            backend: BackendKind::Headless,
            socket_name: self.socket_name.clone(),
            initial_size: size,
            spawn_command: Vec::new(),
            ready_file: None,
            layouts_dir: Some(self.layouts_dir.clone()),
            workflows_dir: Some(self.workflows_dir.clone()),
            active_layout: Some(self.active_layout.clone()),
            control_socket: self.control_socket.clone(),
            user_theme_path: Some(self.theme_path.clone()),
            keybinds_path: Some(self.keybinds_path.clone()),
            settings_socket_path: Some(self.settings_socket_path.clone()),
            shell_ownership: ShellOwnershipMode::Disabled,
            base_shell_ownership: ShellOwnershipMode::Disabled,
            shell_disable_reason: None,
            shell_binary: None,
            broker_binary: None,
            session_mode: false,
            allow_systemd_session: false,
            enable_autostart: false,
            enable_keyring: false,
            frame_scheduling: Some(FrameSchedulingMode::Adaptive),
            render_margin_us: None,
            publish_activation_env: false,
            primary_gpu: None,
            drm_devices: Vec::new(),
            env_drm_devices: None,
        }
    }

    pub fn new_state(
        self,
        display_handle: DisplayHandle,
        socket_name: String,
        size: Size,
    ) -> anyhow::Result<(KylverState, Option<TempDir>)> {
        let theme_store = ThemeStore::load_from_paths(None, Some(self.theme_path));
        let state = KylverState::new_with_config_paths(
            display_handle,
            socket_name,
            size,
            self.track_renderer_buffers,
            Some(&self.layouts_dir),
            Some(&self.workflows_dir),
            Some(&self.active_layout),
            theme_store,
            Some(self.keybinds_path),
            Some(self.settings_socket_path),
        )?;
        Ok((state, self._tmp))
    }
}
