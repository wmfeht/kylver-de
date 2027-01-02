// SPDX-License-Identifier: MIT

use kylver_kit::ShellFonts;
use kylver_luau::{
    KeybindOverrides, ManifestSource, classify_sync_dir_source, default_keybinds_path,
    default_layouts_config_path,
};
use kylver_protocol::ipc::{
    CompositorSnapshot, ControlRequest, ControlResponse,
    default_socket_path as compositor_socket_path, send_request,
};
use kylver_services::{
    HostDetectEnv, HostReloadRunner, SYSTEM_FLATPAK_APP_DIR, ServicePaths, SyncService,
    kylver_config_dir, sync_backups_dir_with_env, sync_config_path_with_env,
    sync_ledger_path_with_env,
};
use kylver_tokens::{
    InputConfigStore, ThemeStore, XdgEnv, default_sync_dirs, kylver_data_dirs,
    kylver_data_file_candidates, user_input_path_with_env,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(super) mod audio;
mod audio_worker;
pub(super) mod autostart;
pub(super) mod bluetooth;
mod brightness_worker;
pub(super) mod config_guard;
pub(super) mod decorations;
pub(super) mod desktop_widgets;
pub(super) mod displays;
pub(super) mod extensions;
pub(super) mod focus;
pub(super) mod hdr;
pub(super) mod input;
pub(super) mod keybinds;
pub(super) mod layouts;
pub(super) mod maintenance;
pub(super) mod network;
pub(super) mod notifications;
pub(super) mod power;
pub(super) mod rules;
pub(super) mod shell;
pub(super) mod sync;
pub(super) mod themes;
pub(super) mod updates;

pub struct LiveSettingsHost {
    theme_store: ThemeStore,
    service_paths: ServicePaths,
    keybinds_path: Option<PathBuf>,
    layouts_config_path: Option<PathBuf>,
    socket_path: PathBuf,
    shell_fonts: Option<&'static ShellFonts>,
    isolated_paths: bool,
    sync_service: SyncService,
    sync_config_path: Option<PathBuf>,
    update_service: kylver_services::UpdateService,
    cached_bar_hidden: Mutex<bool>,
    cached_launcher_diagnostics: Mutex<kylver_services::LauncherProviderDiagnostics>,
    cached_stay_awake: Mutex<bool>,
    cached_backlight_device: Mutex<Option<String>>,
    cached_backlight_available: Mutex<Option<bool>>,
    cached_observed_brightness: Mutex<std::collections::BTreeMap<String, u32>>,
    config_cache: Mutex<config_guard::ConfigCache>,
    brightness_dispatcher: brightness_worker::BrightnessDispatcher,
    audio_volume_dispatcher: audio_worker::AudioVolumeDispatcher,
    cached_observed_audio_volumes: Mutex<std::collections::BTreeMap<crate::host::AudioTarget, f64>>,
}

impl LiveSettingsHost {
    #[must_use]
    pub fn new(shell_fonts: Option<&'static ShellFonts>) -> Self {
        let service_paths = ServicePaths::live();
        let xdg = service_paths
            .xdg_env
            .clone()
            .unwrap_or_else(XdgEnv::from_env);
        let sync_dirs = if service_paths.sync_dirs.is_empty() {
            default_sync_dirs()
        } else {
            service_paths.sync_dirs.clone()
        };
        let sync_config_path = service_paths
            .sync_config
            .clone()
            .or_else(|| sync_config_path_with_env(&xdg));
        let initial_updates = kylver_services::ShellConfig::load_default().updates;
        let update_service = kylver_services::UpdateService::new(initial_updates, &xdg, None);
        let sync_service = SyncService::new(xdg, sync_dirs);
        let socket_path = compositor_socket_path();
        let brightness_dispatcher =
            displays::make_brightness_dispatcher(socket_path.clone(), false);
        let audio_volume_dispatcher = audio::make_audio_volume_dispatcher(socket_path.clone());
        Self {
            theme_store: ThemeStore::load_default(),
            service_paths,
            keybinds_path: default_keybinds_path(),
            layouts_config_path: default_layouts_config_path(),
            socket_path,
            shell_fonts,
            isolated_paths: false,
            sync_service,
            sync_config_path,
            update_service,
            cached_bar_hidden: Mutex::new(false),
            cached_launcher_diagnostics: Mutex::new(
                kylver_services::LauncherProviderDiagnostics::default(),
            ),
            cached_stay_awake: Mutex::new(false),
            cached_backlight_device: Mutex::new(None),
            cached_backlight_available: Mutex::new(None),
            cached_observed_brightness: Mutex::new(std::collections::BTreeMap::new()),
            config_cache: Mutex::new(config_guard::ConfigCache::default()),
            brightness_dispatcher,
            audio_volume_dispatcher,
            cached_observed_audio_volumes: Mutex::new(std::collections::BTreeMap::new()),
        }
    }

    #[must_use]
    pub fn with_service_paths(
        service_paths: ServicePaths,
        keybinds_path: Option<PathBuf>,
        socket_path: PathBuf,
        shell_fonts: Option<&'static ShellFonts>,
    ) -> Self {
        let theme_store = layered_theme_store(&service_paths);
        let sync_config_path = service_paths.sync_config.clone().or_else(|| {
            service_paths
                .shell_config
                .as_deref()
                .and_then(Path::parent)
                .map(|dir| dir.join("sync.toml"))
        });

        let sync_service = isolated_sync_service(&service_paths, &sync_config_path);
        let update_service = match service_paths.shell_config.as_deref().and_then(Path::parent) {
            Some(isolated_root) => kylver_services::UpdateService::offline(
                kylver_tokens::UpdatesConfig::default(),
                isolated_root,
            ),
            None => kylver_services::UpdateService::offline_ephemeral(
                kylver_tokens::UpdatesConfig::default(),
            ),
        };
        let brightness_dispatcher = displays::make_brightness_dispatcher(socket_path.clone(), true);
        let audio_volume_dispatcher = audio::make_audio_volume_dispatcher(socket_path.clone());
        Self {
            theme_store,
            service_paths,
            keybinds_path,
            layouts_config_path: None,
            socket_path,
            shell_fonts,
            isolated_paths: true,
            sync_service,
            sync_config_path,
            update_service,
            cached_bar_hidden: Mutex::new(false),
            cached_launcher_diagnostics: Mutex::new(
                kylver_services::LauncherProviderDiagnostics::default(),
            ),
            cached_stay_awake: Mutex::new(false),
            cached_backlight_device: Mutex::new(None),
            cached_backlight_available: Mutex::new(None),
            cached_observed_brightness: Mutex::new(std::collections::BTreeMap::new()),
            config_cache: Mutex::new(config_guard::ConfigCache::default()),
            brightness_dispatcher,
            audio_volume_dispatcher,
            cached_observed_audio_volumes: Mutex::new(std::collections::BTreeMap::new()),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_layouts_config_path(&mut self, path: PathBuf) {
        self.layouts_config_path = Some(path);
    }

    fn input_config_paths(&self) -> (Vec<PathBuf>, Option<PathBuf>) {
        if !self.isolated_paths {
            let env = XdgEnv::from_env();
            return (
                kylver_data_file_candidates(&env, "input.toml"),
                user_input_path_with_env(&env),
            );
        }
        let system_paths: Vec<PathBuf> = self
            .service_paths
            .system_shell_configs
            .iter()
            .filter_map(|p| p.parent().map(|dir| dir.join("input.toml")))
            .collect();
        let user_path = self
            .service_paths
            .shell_config
            .as_deref()
            .and_then(Path::parent)
            .map(|dir| dir.join("input.toml"));
        (system_paths, user_path)
    }

    fn input_config_store(&self) -> InputConfigStore {
        let (system_paths, user_path) = self.input_config_paths();
        InputConfigStore::load_from_layers(system_paths, user_path)
    }

    fn autostart_dirs_isolated(&self) -> (PathBuf, Vec<PathBuf>) {
        let user_dir = self.config_root().join("autostart");
        let system_dirs: Vec<PathBuf> = self
            .service_paths
            .system_shell_configs
            .iter()
            .filter_map(|p| p.parent().map(|dir| dir.join("autostart")))
            .collect();
        (user_dir, system_dirs)
    }

    fn send_ipc(&self, req: &ControlRequest) -> Result<ControlResponse, String> {
        send_request(&self.socket_path, req).map_err(|err| err.to_string())
    }

    fn dispatch_shell_settings(
        &self,
        action: &str,
        args: Vec<String>,
    ) -> Result<Option<Value>, String> {
        let resp = self.send_ipc(&ControlRequest::ShellDispatch {
            target: "settings".to_owned(),
            action: action.to_owned(),
            args,
        })?;
        match resp {
            ControlResponse::Ok { data, .. } => Ok(data),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn shell_snapshot<T: serde::de::DeserializeOwned>(&self, action: &str) -> Option<T> {
        let data = self.dispatch_shell_settings(action, Vec::new()).ok()??;
        serde_json::from_value(data).ok()
    }

    fn shell_action(&self, action: &str, args: Vec<String>) -> Result<(), String> {
        self.dispatch_shell_settings(action, args).map(|_| ())
    }

    fn load_keybind_overrides(&self) -> KeybindOverrides {
        self.load_keybind_overrides_tracked()
    }

    fn save_keybind_overrides(&self, overrides: &KeybindOverrides) -> Result<(), String> {
        let Some(path) = self.keybinds_path.as_deref() else {
            return Err("Could not determine keybinds.toml path".to_owned());
        };
        overrides
            .save_atomic(path)
            .map_err(|err| format!("Failed to save keybinds.toml: {err}"))?;
        self.record_saved(config_guard::SavedConfig::Keybinds(overrides));
        Ok(())
    }

    fn query_compositor_status_result(&self) -> Result<CompositorSnapshot, String> {
        match self.send_ipc(&ControlRequest::Status)? {
            ControlResponse::Ok {
                data: Some(value), ..
            } => serde_json::from_value(value)
                .map_err(|err| format!("Failed to decode compositor status: {err}")),
            ControlResponse::Ok { data: None, .. } => {
                Err("Compositor status response did not include window data".to_owned())
            }
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn query_compositor_status(&self) -> Option<CompositorSnapshot> {
        self.query_compositor_status_result().ok()
    }

    fn config_root(&self) -> PathBuf {
        self.service_paths
            .shell_config
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(kylver_config_dir)
            .unwrap_or_else(|| PathBuf::from(".config/kylver"))
    }

    fn find_bundled_subdir(sub: &str, name: &str) -> PathBuf {
        let env = XdgEnv::from_env();
        let env_var = match sub {
            "extensions" => Some("KYLVER_EXTENSIONS_DIR"),
            "layouts" => Some("KYLVER_LAYOUTS_DIR"),
            "decorations" => Some("KYLVER_DECORATIONS_DIR"),
            "workflows" => Some("KYLVER_WORKFLOWS_DIR"),
            _ => None,
        };
        let env_override = env_var
            .and_then(std::env::var_os)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::find_bundled_subdir_with(&env, env_override.as_deref(), sub, name)
    }

    #[must_use]
    pub fn find_bundled_subdir_with(
        env: &XdgEnv,
        env_override: Option<&Path>,
        sub: &str,
        name: &str,
    ) -> PathBuf {
        let mut candidates = Vec::new();
        if let Some(dir) = env_override.filter(|p| !p.as_os_str().is_empty()) {
            candidates.push(dir.join(name));
        }
        let data_dirs = kylver_data_dirs(env, sub);

        let mut add = |candidate| {
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        };
        for root in data_dirs.iter().rev() {
            add(root.join(name));
        }
        if let Some(cwd) = env.cwd.as_deref().filter(|p| !p.as_os_str().is_empty()) {
            add(cwd.join(sub).join(name));
        }
        if let Some(exe_dir) = env.exe_dir.as_deref().filter(|p| !p.as_os_str().is_empty()) {
            add(exe_dir.join("../..").join(sub).join(name));
        }
        if let Some(existing) = candidates.into_iter().find(|path| path.is_dir()) {
            return existing;
        }
        data_dirs
            .into_iter()
            .next()
            .unwrap_or_else(|| PathBuf::from("/usr/share/kylver").join(sub))
            .join(name)
    }
}

fn layered_theme_store(service_paths: &ServicePaths) -> ThemeStore {
    let system_themes = if service_paths.system_themes.is_empty() {
        service_paths.system_theme.clone().into_iter().collect()
    } else {
        service_paths.system_themes.clone()
    };
    let themes_dirs = if service_paths.themes_dirs.is_empty() {
        kylver_tokens::loader::themes_dirs_for_layers(
            &system_themes,
            service_paths.user_theme.as_deref(),
        )
    } else {
        service_paths.themes_dirs.clone()
    };
    let wallpaper_state_path = service_paths
        .state_dir
        .as_ref()
        .map(|dir| dir.join("wallpapers.toml"));
    ThemeStore::load_from_layers_full(
        system_themes,
        service_paths.user_theme.clone(),
        themes_dirs,
        wallpaper_state_path,
        service_paths.wallpaper_dirs.clone(),
    )
}

fn isolated_sync_service(
    service_paths: &ServicePaths,
    sync_config_path: &Option<PathBuf>,
) -> SyncService {
    let has_sync_paths = !service_paths.sync_dirs.is_empty() || service_paths.sync_config.is_some();
    if service_paths.xdg_env.is_none() && !has_sync_paths {
        return SyncService::offline();
    }
    let xdg = service_paths.xdg_env.clone().unwrap_or_default();
    let ledger_path = service_paths
        .state_dir
        .as_ref()
        .map(|dir| dir.join("sync-state.json"))
        .or_else(|| sync_ledger_path_with_env(&xdg));
    let backups_dir = service_paths
        .state_dir
        .as_ref()
        .map(|dir| dir.join("sync-backups"))
        .or_else(|| sync_backups_dir_with_env(&xdg));
    let detector = Arc::new(HostDetectEnv::new(
        service_paths.path_dirs.clone(),
        xdg.data_home()
            .map(|d| d.join("flatpak").join("app"))
            .into_iter()
            .chain(std::iter::once(PathBuf::from(SYSTEM_FLATPAK_APP_DIR)))
            .collect(),
    ));
    let reloader = Arc::new(HostReloadRunner::new());
    let tagged_dirs: Vec<(PathBuf, ManifestSource)> = service_paths
        .sync_dirs
        .iter()
        .map(|dir| (dir.clone(), classify_sync_dir_source(dir, &xdg)))
        .collect();
    SyncService::with_env_and_runners(
        xdg,
        tagged_dirs,
        sync_config_path.clone(),
        ledger_path,
        backups_dir,
        detector,
        reloader,
    )
}
