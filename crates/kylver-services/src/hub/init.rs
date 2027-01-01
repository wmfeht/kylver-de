// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, RwLock};

use super::{
    CaptureServiceSnapshot, OwnedRuntime, ServiceHub, ServiceHubInner, ServicePaths, ServiceSlice,
    ShellSnapshot, SliceRevisions,
};
use crate::launcher::{AppOverrideStore, LoadFromParams, PinStore};
use crate::{
    BluetoothService, ClipboardHistoryPaths, ClipboardHistoryService, ClockSnapshot,
    CommandHistoryStore, DEFAULT_ICON_CACHE_CAPACITY, Fcitx5Service, HostDetectEnv,
    HostReloadRunner, IdleService, KylverCompositorSnapshot, LauncherHistoryStore,
    LauncherSnapshot, MediaService, MonitorBrightnessService, MonitorSnapshot, NetworkService,
    NotificationPaths, NotificationService, PipeWireService, PolkitAgent, PortalPickerService,
    PowerService, SYSTEM_FLATPAK_APP_DIR, ShellConfig, SyncService, ThemePaletteSummary,
    ThemeService, ThumbnailManager, TrayService, UpdatePaths, UpdateService, XdgIconCache,
    clipboard_history, notifications, scan_path_executables_from, sync,
};

use super::decorations::evaluate_shell_decoration;

impl ServiceHub {
    #[must_use]
    pub fn new() -> Self {
        Self::with_paths(ServicePaths::live())
    }

    #[must_use]
    pub fn offline() -> Self {
        Self::with_paths(ServicePaths::offline())
    }

    #[must_use]
    pub fn offline_with_monitors(monitors: MonitorBrightnessService) -> Self {
        Self::with_paths_and_monitors(ServicePaths::offline(), monitors)
    }

    #[must_use]
    pub fn with_paths(paths: ServicePaths) -> Self {
        Self::with_paths_and_monitors(paths, MonitorBrightnessService::offline())
    }

    #[must_use]
    pub fn with_paths_and_monitors(
        paths: ServicePaths,
        monitors: MonitorBrightnessService,
    ) -> Self {
        let (owned_rt, handle) = OwnedRuntime::new();
        monitors.attach_runtime(handle.clone());

        let (startup, seed) = Startup::load(&paths, monitors);
        let launcher_history = seed.launcher.launcher_history.clone();
        let initial_wallpapers =
            crate::theme::discover_wallpaper_paths(startup.theme.wallpaper_dirs());
        let (initial, decorations) = startup.snapshot(&paths, seed);
        let inner = Arc::new(ServiceHubInner {
            state: RwLock::new(Arc::new(initial)),
            subscribers: Mutex::new(Vec::new()),
            clock_seconds_needed: AtomicBool::new(false),
            clock_wake: tokio::sync::Notify::new(),
            theme: startup.theme,
            wallpaper_catalog: Mutex::new(initial_wallpapers),
            decorations: Mutex::new(decorations),
            icon_cache: startup.icon_cache,
            tray: startup.tray,
            media: startup.media,
            network: startup.network,
            power: startup.power,
            pipewire: startup.pipewire,
            bluetooth: startup.bluetooth,
            notifications: startup.notifications,
            fcitx5: startup.fcitx5,
            clipboard: startup.clipboard,
            idle: startup.idle,
            monitors: startup.monitors,
            backlight_root: RwLock::new(None),
            leds_root: RwLock::new(None),
            polkit: startup.polkit,
            portal_picker: startup.portal_picker,
            updates: startup.updates,
            thumbnails: startup.thumbnails,
            sync: startup.sync,
            input_store: startup.input_store,
            sync_trigger_tx: Mutex::new(None),
            launcher_history,
            file_index_lease: Mutex::new(None),
            theme_mutation_lock: Mutex::new(()),
            pins_write_lock: Mutex::new(()),
            pins_write_rev: AtomicU64::new(0),
            app_overrides_write_lock: Mutex::new(()),
            app_overrides_write_rev: AtomicU64::new(0),
            paths,
            running: Arc::new(AtomicBool::new(false)),
            session_running: Arc::new(AtomicBool::new(false)),
            runtime_handle: handle,
            watchers: Mutex::new(Vec::new()),
            tasks: Mutex::new(Vec::new()),
        });

        inner.connect_subscriptions();
        owned_rt.attach(&inner);
        Self {
            _runtime: Arc::new(owned_rt),
            inner,
        }
    }
}

// Construct the services before sampling them so the initial state is coherent
// and no callback can publish a partial snapshot.
struct ShellSeed {
    config: ShellConfig,
    compositor: KylverCompositorSnapshot,
    launcher: LauncherSnapshot,
}

struct Startup {
    theme: ThemeService,
    icon_cache: Arc<XdgIconCache>,
    tray: TrayService,
    media: MediaService,
    network: NetworkService,
    power: PowerService,
    pipewire: PipeWireService,
    bluetooth: BluetoothService,
    notifications: NotificationService,
    fcitx5: Fcitx5Service,
    clipboard: ClipboardHistoryService,
    idle: IdleService,
    monitors: MonitorBrightnessService,
    polkit: PolkitAgent,
    portal_picker: PortalPickerService,
    updates: UpdateService,
    thumbnails: ThumbnailManager,
    sync: SyncService,
    input_store: kylver_tokens::InputConfigStore,
}

impl Startup {
    fn load(paths: &ServicePaths, monitors: MonitorBrightnessService) -> (Self, ShellSeed) {
        let theme = paths.load_theme();
        let icon_cache = Arc::new(XdgIconCache::with_roots(
            DEFAULT_ICON_CACHE_CAPACITY,
            paths.icon_dirs.clone(),
            paths.icon_themes.clone(),
        ));
        let seed = paths.load_shell_seed(&theme, &icon_cache);
        let initial_variant = seed
            .config
            .theme_variant(&theme.committed_snapshot().active_preset);
        let sync = paths.load_sync();
        sync.set_default_tone(initial_variant);
        let notifications = paths.load_notifications(&seed.config);
        let updates = paths.load_updates(&seed.config, notifications.clone());
        let services = Self {
            theme,
            icon_cache,
            tray: TrayService::with_icon_paths(
                paths.icon_dirs.clone(),
                paths.cache_path("tray-icons"),
            ),
            media: MediaService::offline_with_cache_dir(paths.cache_path("mpris-art")),
            network: if paths.xdg_env.is_some() {
                NetworkService::with_sys_net_root(PathBuf::from("/sys/class/net"))
            } else {
                NetworkService::offline()
            },
            power: paths
                .state_dir
                .as_ref()
                .map(|d| PowerService::with_usage_path(d.join("battery/usage.json")))
                .unwrap_or_else(PowerService::offline),
            pipewire: paths
                .state_dir
                .as_ref()
                .map(|d| PipeWireService::offline_with_route_store(d.join("audio-routes.toml")))
                .unwrap_or_else(PipeWireService::offline),
            bluetooth: BluetoothService::offline(),
            idle: paths
                .state_dir
                .as_ref()
                .map(|d| IdleService::with_flag_path(d.join("indicators/stay-awake")))
                .unwrap_or_else(IdleService::offline),
            fcitx5: paths
                .fcitx5_profile
                .as_ref()
                .map(|p| Fcitx5Service::with_profile_path(p.clone()))
                .unwrap_or_else(Fcitx5Service::offline),
            clipboard: paths
                .state_dir
                .as_ref()
                .map(|d| {
                    ClipboardHistoryService::offline(
                        ClipboardHistoryPaths::from_root(d.clone()),
                        clipboard_history::DEFAULT_MAX_ENTRIES,
                    )
                })
                .unwrap_or_else(|| {
                    ClipboardHistoryService::in_memory(clipboard_history::DEFAULT_MAX_ENTRIES)
                }),

            notifications,
            thumbnails: ThumbnailManager::new(paths.cache_path("thumbnails")),
            polkit: PolkitAgent::offline(),
            portal_picker: PortalPickerService::offline(),
            updates,
            sync,
            input_store: paths.load_input_store(),
            monitors,
        };
        (services, seed)
    }

    fn snapshot(
        &self,
        paths: &ServicePaths,
        seed: ShellSeed,
    ) -> (ShellSnapshot, kylver_luau::DecorationPluginRegistry) {
        let initial_theme = seed.config.shell_theme(self.theme.snapshot());
        let mut decorations = kylver_luau::DecorationPluginRegistry::discover(
            paths.decoration_dirs.clone(),
            Some(initial_theme.tokens.decoration.as_str()),
        );
        let initial_decoration = evaluate_shell_decoration(&mut decorations, &initial_theme.tokens);

        let initial = ShellSnapshot {
            compositor: seed.compositor,
            keybinds: Arc::new(Vec::new()),
            clock: ClockSnapshot::now(),
            theme: initial_theme,
            decoration: initial_decoration,
            config: seed.config,
            launcher: Arc::new(seed.launcher),
            tray: self.tray.snapshot(),
            media: self.media.snapshot(),
            network: self.network.snapshot(),
            power: self.power.snapshot(),
            pipewire: self.pipewire.snapshot(),
            idle: self.idle.snapshot(),
            fcitx5: self.fcitx5.snapshot(),
            bluetooth: self.bluetooth.snapshot(),
            clipboard: Arc::new(self.clipboard.list()),
            notifications: Arc::new(self.notifications.snapshot()),
            capture: CaptureServiceSnapshot::default(),
            brightness_by_connector: self.monitors.snapshot(),
            monitor: MonitorSnapshot::default(),
            polkit: self.polkit.snapshot(),
            portal_picker: self.portal_picker.snapshot(),
            updates: self.updates.snapshot(),
            slices: SliceRevisions::initial(),
            revision: 1,
        };

        (initial, decorations)
    }
}

impl ServicePaths {
    fn load_updates(
        &self,
        config: &ShellConfig,
        notifications: NotificationService,
    ) -> UpdateService {
        if let (Some(cache), Some(state)) = (self.cache_dir.as_ref(), self.state_dir.as_ref()) {
            let paths = UpdatePaths {
                check_cache: Some(cache.join(kylver_tokens::updates::UPDATE_CHECK_CACHE_FILENAME)),
                notes_cache: Some(cache.join(kylver_tokens::updates::RELEASE_NOTES_CACHE_FILENAME)),
                state_file: Some(state.join(kylver_tokens::updates::UPDATE_STATE_FILENAME)),
            };
            return UpdateService::from_parts(
                config.updates,
                kylver_tokens::BuildInfo::current(),
                kylver_tokens::updates::detect_install_source(),
                paths,
                crate::updates::ProbeEndpoints::default(),
                Some(notifications),
                crate::updates::update_checks_disabled_by_env(),
            );
        }
        UpdateService::offline_ephemeral(config.updates)
    }
    fn cache_path(&self, name: &str) -> PathBuf {
        self.cache_dir
            .as_ref()
            .map(|dir| dir.join(name))
            .unwrap_or_default()
    }

    fn load_theme(&self) -> ThemeService {
        let wallpaper_state_path = self
            .state_dir
            .as_ref()
            .map(|d| d.join("wallpapers.toml"))
            .or_else(|| {
                self.user_theme
                    .as_deref()
                    .and_then(Path::parent)
                    .map(|p| p.join("wallpapers.toml"))
            });
        let system_themes = if self.system_themes.is_empty() {
            self.system_theme.clone().into_iter().collect()
        } else {
            self.system_themes.clone()
        };
        let themes_dirs = if self.themes_dirs.is_empty() {
            kylver_tokens::loader::themes_dirs_for_layers(
                &system_themes,
                self.user_theme.as_deref(),
            )
        } else {
            self.themes_dirs.clone()
        };
        ThemeService::from_layers_full(
            system_themes,
            self.user_theme.clone(),
            themes_dirs,
            wallpaper_state_path,
            self.wallpaper_dirs.clone(),
        )
    }

    fn load_shell_config(&self) -> ShellConfig {
        let config_layers = self.shell_config_layers();
        if config_layers.is_empty() {
            ShellConfig::default()
        } else {
            match ShellConfig::load_layered(&config_layers) {
                Ok(cfg) => cfg,
                Err(err) => {
                    tracing::warn!(target: "kylver_services",
                        error = %err,
                        "failed to parse layered shell.toml; falling back to defaults"
                    );
                    ShellConfig::default()
                }
            }
        }
    }

    fn load_shell_seed(&self, theme: &ThemeService, icon_cache: &XdgIconCache) -> ShellSeed {
        let config = self.load_shell_config();
        let compositor = KylverCompositorSnapshot::disconnected();
        let theme_entries = theme.available_theme_palettes();
        let theme_names: Vec<String> = theme_entries.iter().map(|(slug, _)| slug.clone()).collect();
        let theme_palettes: BTreeMap<String, ThemePaletteSummary> =
            theme_entries.into_iter().collect();
        let command_history = self
            .command_history
            .as_deref()
            .map(CommandHistoryStore::load_from_path)
            .unwrap_or_default();
        let path_executables = scan_path_executables_from(&self.path_dirs);
        let launcher_history = self
            .launcher_history
            .clone()
            .map_or_else(LauncherHistoryStore::in_memory, LauncherHistoryStore::open);
        let pins = self
            .pins
            .as_deref()
            .map(PinStore::load_or_default)
            .unwrap_or_default();
        let app_overrides = self
            .app_overrides
            .as_deref()
            .map(AppOverrideStore::load_or_default)
            .unwrap_or_default();
        let mut launcher = LauncherSnapshot::load_from_with_loaded_pins(LoadFromParams {
            app_dirs: &self.app_dirs,
            pins: Some(pins),
            app_overrides: Some(app_overrides),
            recent_xbel_path: self.recent_xbel.as_deref(),
            max_recent: config.launcher.max_recent,
            windows: compositor.open_windows(),
            icon_cache: Some(icon_cache),
            theme_names: &theme_names,
        })
        .with_theme_palettes(theme_palettes)
        .with_command_runner_data(command_history, path_executables)
        .with_launcher_history(launcher_history);
        launcher.apply_hidden_apps(&config.launcher.hidden_apps);

        ShellSeed {
            config,
            compositor,
            launcher,
        }
    }

    fn load_notifications(&self, config: &ShellConfig) -> NotificationService {
        if let Some(state_dir) = self.state_dir.as_deref() {
            let image_cache = self
                .cache_dir
                .as_ref()
                .map(|c| c.join("notification-icons"))
                .unwrap_or_else(|| state_dir.join("ephemeral-images"));
            let resolver = notifications::images::NotificationImageResolver::with_roots_and_cache(
                self.icon_dirs.clone(),
                self.icon_themes.clone(),
                image_cache,
            );
            let sound = if self.icon_themes.is_none() {
                notifications::sound::SoundPlayer::system()
            } else {
                notifications::sound::SoundPlayer::disabled()
            };
            NotificationService::offline_with_deps(
                config.notifications.clone(),
                NotificationPaths::from_dir(state_dir),
                resolver,
                sound,
            )
        } else {
            NotificationService::in_memory(config.notifications.clone())
        }
    }

    fn load_sync(&self) -> SyncService {
        if let Some(xdg) = self.xdg_env.clone() {
            let sync_config_path = self
                .sync_config
                .clone()
                .or_else(|| sync::sync_config_path_with_env(&xdg));
            let ledger_path = self
                .state_dir
                .as_ref()
                .map(|d| d.join("sync-state.json"))
                .or_else(|| sync::sync_ledger_path_with_env(&xdg));
            let backups_dir = self
                .state_dir
                .as_ref()
                .map(|d| d.join("sync-backups"))
                .or_else(|| sync::sync_backups_dir_with_env(&xdg));
            let detector = Arc::new(HostDetectEnv::new(
                self.path_dirs.clone(),
                xdg.data_home()
                    .map(|d| d.join("flatpak").join("app"))
                    .into_iter()
                    .chain(std::iter::once(PathBuf::from(SYSTEM_FLATPAK_APP_DIR)))
                    .collect(),
            ));
            let reloader = Arc::new(HostReloadRunner::new());
            let tagged_dirs: Vec<(PathBuf, kylver_luau::ManifestSource)> = self
                .sync_dirs
                .iter()
                .map(|dir| {
                    (
                        dir.clone(),
                        kylver_luau::classify_sync_dir_source(dir, &xdg),
                    )
                })
                .collect();
            SyncService::with_env_and_runners(
                xdg,
                tagged_dirs,
                sync_config_path,
                ledger_path,
                backups_dir,
                detector,
                reloader,
            )
        } else {
            SyncService::offline()
        }
    }

    fn load_input_store(&self) -> kylver_tokens::InputConfigStore {
        if let Some(input_path) = self.input_config.clone() {
            kylver_tokens::InputConfigStore::load_from_paths(None, Some(input_path))
        } else {
            kylver_tokens::InputConfigStore::in_memory(kylver_tokens::InputConfig::default())
        }
    }
}

impl ServiceHubInner {
    fn connect_subscriptions(self: &Arc<Self>) {
        self.clipboard
            .subscribe(self.on_arc_change(ServiceSlice::Clipboard, |s| &mut s.clipboard));
        self.notifications.subscribe(self.on_notifications_change());
        self.monitors
            .subscribe(self.on_change(ServiceSlice::Monitors, |s| &mut s.brightness_by_connector));
        self.polkit
            .subscribe(self.on_change(ServiceSlice::Polkit, |s| &mut s.polkit));
        let portal_weak = Arc::downgrade(self);
        self.portal_picker.subscribe(move |picker_snap| {
            let Some(inner) = portal_weak.upgrade() else {
                return;
            };
            let mut enriched = picker_snap.clone();
            let launcher = Arc::clone(&inner.snapshot_arc().launcher);
            crate::portal_picker::enrich_portal_picker_snapshot_from_launcher(
                &mut enriched,
                &launcher,
            );
            inner.set_slice(
                ServiceSlice::PortalPicker,
                |s| &mut s.portal_picker,
                enriched,
            );
        });
        self.updates.subscribe(Arc::new(
            self.on_change(ServiceSlice::Updates, |s| &mut s.updates),
        ));
        self.fcitx5
            .subscribe(self.on_change(ServiceSlice::Fcitx5, |s| &mut s.fcitx5));
        let weak = Arc::downgrade(self);
        self.subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(super::SubscriberEntry {
                interest: Some(&[ServiceSlice::Config, ServiceSlice::Theme]),
                listener: Arc::new(move |snap| {
                    if let Some(inner) = weak.upgrade() {
                        inner.on_appearance_variant_update(snap);
                    }
                }),
            });
    }

    fn on_appearance_variant_update(&self, snap: &ShellSnapshot) {
        let committed_slug = self.theme.committed_snapshot().active_preset;
        let next_tone = snap.config.theme_variant(&committed_slug);
        if self.sync.set_default_tone(next_tone) {
            self.request_sync(false);
        }
    }

    fn on_notifications_change(
        self: &Arc<Self>,
    ) -> impl Fn(&crate::NotificationSnapshot) + 'static {
        let weak = Arc::downgrade(self);
        move |next| {
            if let Some(inner) = weak.upgrade() {
                inner.mutate_slices(|snap| {
                    let pruned = snap.capture.prune_notification_paths(next);
                    let notif_changed = if *snap.notifications != *next {
                        snap.notifications = Arc::new(next.clone());
                        true
                    } else {
                        false
                    };
                    let mut changed = Vec::new();
                    if notif_changed {
                        changed.push(ServiceSlice::Notifications);
                    }
                    if pruned {
                        changed.push(ServiceSlice::Capture);
                    }
                    changed
                });
            }
        }
    }

    // Avoid services retaining their own hub. Clone only for a live subscriber.
    fn on_change<T: ?Sized + ToOwned + 'static>(
        self: &Arc<Self>,
        slice: ServiceSlice,
        field: fn(&mut ShellSnapshot) -> &mut T::Owned,
    ) -> impl Fn(&T) + use<T>
    where
        T::Owned: PartialEq,
    {
        let weak = Arc::downgrade(self);
        move |next| {
            if let Some(inner) = weak.upgrade() {
                inner.set_slice(slice, field, next.to_owned());
            }
        }
    }

    fn on_arc_change<T: ?Sized + ToOwned + 'static>(
        self: &Arc<Self>,
        slice: ServiceSlice,
        field: fn(&mut ShellSnapshot) -> &mut Arc<T::Owned>,
    ) -> impl Fn(&T) + use<T>
    where
        T::Owned: PartialEq,
    {
        let weak = Arc::downgrade(self);
        move |next| {
            if let Some(inner) = weak.upgrade() {
                inner.mutate_slice(slice, |snap| {
                    let slot = field(snap);
                    let owned = next.to_owned();
                    if **slot == owned {
                        return false;
                    }
                    *slot = Arc::new(owned);
                    true
                });
            }
        }
    }
}
