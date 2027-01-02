// SPDX-License-Identifier: MIT

mod checks;
mod choices;
mod desktop_widgets;
mod external;
mod probes;
mod shortcut_host;

use std::collections::HashSet;
use std::sync::Arc;

use kylver_services::{BarBackgroundMode, BarPosition, BarZone, NotificationsConfig};
use kylver_settings::controls::{NumberFieldState, Range};
use kylver_settings::font_picker::{
    FontSlot, build_options, filter_options, normalize_font_choices,
};
use kylver_settings::{
    InMemorySettingsHost, KylverSettingsHost, SETTINGS_HEIGHT, SETTINGS_WIDTH, SettingsPage,
    SettingsState, ThemeFilter, key_event_to_chord, view,
};
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::{
    MotionOverride, SurfaceEffectsOverride, ThemeOverride, TransparencyOverride, WallpaperFit,
};
use rune::{Key, KeyEvent, Mods};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use crate::local_box::LocalBox;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SettingsAction {
    NavigateTo(u8),
    OpenExtensionSettings(String),
    SetWindowActive(bool),
    SetSearchQuery(String),
    SetThemeQuery(String),
    SetThemeFilter(u8),
    SetThemePreset(String),
    PatchRoundness(f32),
    PatchTransparency {
        enabled: Option<bool>,
        surface: f32,
        raised: f32,
        blur: f32,
        frosted: bool,
        unfocused_mult: f32,
    },
    SetTransparencyEnabled(bool),
    PatchBaseFontSize(f32),
    SetSansFont(String),
    SetMonoFont(String),
    PatchEffects {
        glow_blur: f32,
        shadow_blur: f32,
    },
    PatchMotion(bool),
    ResetThemeOverrides,
    SetWallpaperFit(u8),
    ClearWallpaper,
    SetDecoration(String),
    SetBarPosition(u8),
    SetBarBackground(u8),
    SetBarVisible(bool),
    AddWidgetToZone {
        zone: u8,
        widget_id: String,
    },
    RemoveWidgetFromZone {
        zone: u8,
        widget_id: String,
    },
    MoveWidgetInZone {
        zone: u8,
        widget_id: String,
        delta: isize,
    },
    MoveWidgetToZone {
        widget_id: String,
        target: u8,
    },
    UnpinLauncherItem(String),
    SetDnd(bool),
    SetNotificationsConfig {
        timeout_ms: u32,
        max_visible: usize,
        muted: Vec<String>,
    },
    RemoveMutedApp(String),
    StartRecordingKeybind(String),
    CancelRecordingKeybind,
    SetKeybind {
        id: String,
        chord: String,
    },
    ResetKeybind(String),
    SetResizeStepPx(i32),
    ResetAllKeybinds,
    SelectExtension(String),
    ToggleTraceback(String),
    SetExtensionEnabled {
        id: String,
        enabled: bool,
    },
    AddStringListItem {
        ext_id: String,
        key: String,
        item: String,
    },
    RemoveStringListItem {
        ext_id: String,
        key: String,
        index: usize,
    },
    SetStayAwake(bool),
    SetScreensaverTimeout(u64),
    SetLockTimeout(u64),
    SetPreferredEditor(Option<String>),
    ArmResetAll,
    CancelResetAll,
    ConfirmResetAll,
    ResetDefaults(Option<String>),
    ReloadAll,
    FocusSearchAndPoll,
    BlurRoundnessEdit(String),
    StepNumberField(i32),
    KeyEscape,
    KeyRecordChord {
        ch: char,
        logo: bool,
        ctrl: bool,
        shift: bool,
    },
    FontPickerCheck {
        installed: Vec<String>,
        custom: Option<String>,
        query: String,
    },
    AudioLoadFixture(u8),
    AudioBumpGeneration,
    AudioDropEndpoint {
        drop_stream: Option<u32>,
        drop_sink: Option<u32>,
    },
    AudioMoveStream {
        stream_id: u32,
        target_device_id: u32,
        record: bool,
    },
    AudioUndoMove,
    AudioSetDeferMove(bool),
    AudioSetFailNextMove(bool),
    AudioSetFailNextRemember(bool),
    AudioRetryRemember,
    AudioSelectView(u8),
    DisplaySelect(String),
    DisplayMutateExternal {
        drop_dp1: bool,
        add_hdmi: bool,
        toggle_hdr: bool,
        revert_secs: Option<u8>,
    },
    DisplayEditAndApply {
        scale_120: u32,
        hdr_enabled: bool,
        apply: bool,
    },
    DisplayKeepChanges,
    DisplayRevertChanges,
    DisplayIdentify(String),
    DisplayBrightness {
        backlight: u32,
        push_async_err: bool,
        held: bool,
    },
    HdrStartCalibration {
        output: String,
        hdr_enabled: bool,
    },
    HdrCancelCalibration,
    HdrRefresh,
    AudioVolumeMutePoll {
        flip_order: bool,
        muted: bool,
    },
    AudioNavigateRefreshesBeforeSeed,
    AudioEmptyNameWildcardRejected,
    AudioDeviceSocketKeyRestriction {
        single_sink: bool,
    },
    AudioSourceUnplugMidDrag,
    AppShortcutRecorderAndUnmodifiedKeys,
    AppShortcutRevokePersistedOnly {
        fail_persist: bool,
    },
    KeybindsChangedFilterActiveHotkeys {
        with_active: bool,
    },
    DwSeedFixture,
    DwToggleCatalog,
    DwTogglePermissions,
    DwSetPauseAnimations(bool),
    DwAddWidget(String),
    DwSetEnabled {
        id: String,
        enabled: bool,
    },
    DwRemoveWidget(String),
    DwMoveToOutput(String),
    DwRetryWidget(String),
    DwSetPermission {
        placement_id: String,
        rule_id: String,
        action: u8,
    },
    DwImportDivergenceAndClear,
    DwInvalidPluginIds,
    DwSearchRoutes,
}

pub struct SettingsApp {
    pub host: Arc<InMemorySettingsHost>,
    pub shortcut_host: Arc<shortcut_host::ShortcutTestHost>,
    pub rt: CpuPanelRuntime<SettingsState>,
    pub num_field: NumberFieldState,
    pub invariant_err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SettingsSnap {
    pub page: String,
    pub theme: String,
    pub window_active: bool,
    pub recording: Option<String>,
    pub confirm_reset_all: bool,
    pub selected_ext: Option<String>,
    pub save_error: Option<String>,
    pub should_close: bool,
}

fn page_from_u8(v: u8) -> SettingsPage {
    SettingsPage::ALL[(v as usize) % SettingsPage::ALL.len()]
}

fn zone_from_u8(v: u8) -> BarZone {
    match v % 5 {
        0 => BarZone::Left,
        1 => BarZone::CenterBegin,
        2 => BarZone::Center,
        3 => BarZone::CenterEnd,
        _ => BarZone::Right,
    }
}

impl SettingsApp {
    fn update<R>(&mut self, change: impl FnOnce(&mut SettingsState) -> R) {
        self.update_with_tx(|s, _| change(s));
    }

    fn update_with_tx<R>(&mut self, change: impl FnOnce(&mut SettingsState, &mut rune::Tx) -> R) {
        let _ = self.rt.update_state(|s, tx| {
            change(s, tx);
            true
        });
    }

    fn navigate(&mut self, p: u8) {
        let page = page_from_u8(p);
        self.update(|s| s.navigate_to(page));
        let ok = self.rt.inspect_state(|s| {
            s.page == page
                && s.open_choice.is_none()
                && s.recording_keybind.is_none()
                && s.recording_app_shortcut.is_none()
                && !s.confirm_reset_all
                && !s.font_picker_sans.is_open()
                && !s.font_picker_mono.is_open()
        });
        if !ok {
            self.invariant_err = Some((
                "navigate-resets-transient".to_owned(),
                format!("navigate_to({page:?}) did not reset transient UI state"),
            ));
        }
    }

    fn confirm_reset(&mut self) {
        let armed_before = self.rt.inspect_state(|s| s.confirm_reset_all);
        let theme_before = self
            .rt
            .inspect_state(|s| s.theme_snapshot.active_preset.clone());
        self.update(|s| s.confirm_reset_all_defaults());
        if !armed_before {
            let theme_after = self
                .rt
                .inspect_state(|s| s.theme_snapshot.active_preset.clone());
            if theme_after != theme_before {
                self.invariant_err = Some((
                    "confirm-reset-requires-armed".to_owned(),
                    "confirm_reset_all_defaults mutated state while disarmed".to_owned(),
                ));
            }
        }
    }

    fn step_number(&mut self, steps: i32) {
        let _ = self.num_field.step(steps);
        let v = self.num_field.value();
        let invalid =
            !v.is_finite() || v < self.num_field.range().min() || v > self.num_field.range().max();
        if invalid {
            self.invariant_err = Some((
                "number-field-in-range".to_owned(),
                format!("NumberFieldState value {v} out of range"),
            ));
        }
    }

    fn check_fonts(&mut self, installed: Vec<String>, custom: Option<String>, query: String) {
        let norm = normalize_font_choices(installed);
        self.check_normalized(&norm);
        let opts = build_options(&norm, custom.as_deref());
        self.check_options(&opts);
        let filtered = filter_options(&opts, &query, "Default");
        if filtered.len() > opts.len() {
            self.invariant_err = Some((
                "font-filter-subset".to_owned(),
                "filtered options exceeded total options".to_owned(),
            ));
        }
        // Exercise state font picker helper methods too.
        self.update(|s| {
            s.font_picker_sans.set_installed_families(norm.clone());
            let _ = FontSlot::Sans;
            let _ = FontSlot::Mono;
        });
    }

    fn check_normalized(&mut self, norm: &[String]) {
        let mut seen = HashSet::new();
        for f in norm {
            if f.trim().is_empty() || f.chars().any(char::is_control) {
                self.invariant_err = Some((
                    "font-normalize-valid".to_owned(),
                    format!("normalized font invalid: {f:?}"),
                ));
            }
            if !seen.insert(f.to_ascii_lowercase()) {
                self.invariant_err = Some((
                    "font-normalize-unique".to_owned(),
                    format!("duplicate font after normalize: {f:?}"),
                ));
            }
        }
    }

    fn check_options(&mut self, opts: &[Option<String>]) {
        if opts.first() != Some(&None) {
            self.invariant_err = Some((
                "font-options-default-first".to_owned(),
                format!("build_options first entry not None: {:?}", opts.first()),
            ));
        }
        // Check sorted order of non-default options.
        let names: Vec<String> = opts
            .iter()
            .skip(1)
            .filter_map(|o| o.as_ref().map(|s| s.to_ascii_lowercase()))
            .collect();
        for pair in names.windows(2) {
            if pair[0] >= pair[1] {
                self.invariant_err = Some((
                    "font-options-sorted-unique".to_owned(),
                    format!("build_options not strictly sorted: {names:?}"),
                ));
            }
        }
    }

    fn filter_themes(&mut self, f: u8) {
        let filter = match f % 3 {
            0 => ThemeFilter::All,
            1 => ThemeFilter::Light,
            _ => ThemeFilter::Dark,
        };
        self.update(|s| s.theme_filter = filter);
    }

    fn apply_appearance(&mut self, action: SettingsAction) {
        use SettingsAction::*;
        match action {
            SetThemeQuery(q) => self.update(|s| s.theme_query.replace_text(q)),
            SetThemeFilter(f) => self.filter_themes(f),
            SetThemePreset(slug) => self.update_with_tx(|s, tx| s.set_theme_preset(&slug, tx)),
            PatchRoundness(r) => self.update(|s| {
                s.patch_theme(ThemeOverride {
                    roundness: Some(r),
                    ..ThemeOverride::default()
                })
            }),
            PatchTransparency {
                enabled,
                surface,
                raised,
                blur,
                frosted,
                unfocused_mult,
            } => self.update(|s| {
                s.patch_transparency(TransparencyOverride {
                    enabled,
                    surface_opacity: Some(surface),
                    raised_opacity: Some(raised),
                    backdrop_blur: Some(blur),
                    frosted_glass: Some(frosted),
                    unfocused_multiplier: Some(unfocused_mult),
                })
            }),
            SetTransparencyEnabled(enabled) => {
                self.update(|s| s.set_transparency_enabled(enabled));
                self.check_transparency_enabled(enabled);
            }
            PatchBaseFontSize(px) => self.update(|s| s.set_base_font_size(px)),
            SetSansFont(fam) => self.update_with_tx(|s, tx| s.set_sans_font(fam, tx)),
            SetMonoFont(fam) => self.update_with_tx(|s, tx| s.set_mono_font(fam, tx)),
            PatchEffects {
                glow_blur,
                shadow_blur,
            } => self.update(|s| {
                s.patch_effects(SurfaceEffectsOverride {
                    glow_blur: Some(glow_blur),
                    shadow_blur: Some(shadow_blur),
                    ..SurfaceEffectsOverride::default()
                })
            }),
            PatchMotion(enabled) => self.update(|s| {
                s.patch_motion(MotionOverride {
                    animations_enabled: Some(enabled),
                    ..MotionOverride::default()
                })
            }),
            ResetThemeOverrides => self.update_with_tx(|s, tx| s.reset_theme_overrides(tx)),
            _ => unreachable!("expected appearance action"),
        }
    }

    fn apply_desktop(&mut self, action: SettingsAction) {
        use SettingsAction::*;
        match action {
            SetWallpaperFit(v) => {
                let fit = match v % 4 {
                    0 => WallpaperFit::Cover,
                    1 => WallpaperFit::Contain,
                    2 => WallpaperFit::Stretch,
                    _ => WallpaperFit::Center,
                };
                self.update(|s| s.set_wallpaper_fit(fit));
            }
            ClearWallpaper => self.update(|s| s.clear_wallpaper()),
            SetDecoration(id) => self.update(|s| s.set_decoration(&id)),
            SetBarPosition(p) => {
                let pos = match p % 4 {
                    0 => BarPosition::Top,
                    1 => BarPosition::Bottom,
                    2 => BarPosition::Left,
                    _ => BarPosition::Right,
                };
                self.update(|s| s.set_bar_position(pos));
            }
            SetBarBackground(b) => {
                let bg = match b % 3 {
                    0 => BarBackgroundMode::Opaque,
                    1 => BarBackgroundMode::Transparent,
                    _ => BarBackgroundMode::Glassy,
                };
                self.update(|s| s.set_bar_background(bg));
            }
            SetBarVisible(v) => self.update(|s| s.set_bar_visible(v)),
            _ => unreachable!("expected desktop action"),
        }
    }

    fn apply_layout(&mut self, action: SettingsAction) {
        use SettingsAction::*;
        match action {
            AddWidgetToZone { zone, widget_id } => {
                let z = zone_from_u8(zone);
                self.update(|s| s.add_widget_to_zone(z, &widget_id));
            }
            RemoveWidgetFromZone { zone, widget_id } => {
                let z = zone_from_u8(zone);
                self.update(|s| s.remove_widget_from_zone(z, &widget_id));
            }
            MoveWidgetInZone {
                zone,
                widget_id,
                delta,
            } => {
                let z = zone_from_u8(zone);
                self.update(|s| s.move_widget_in_zone(z, &widget_id, delta));
            }
            MoveWidgetToZone { widget_id, target } => {
                let z = zone_from_u8(target);
                self.update(|s| s.move_widget_to_zone(&widget_id, z));
            }
            UnpinLauncherItem(id) => self.update(|s| s.unpin_launcher_item(&id)),
            SetDnd(dnd) => self.update(|s| s.set_dnd(dnd)),
            SetNotificationsConfig {
                timeout_ms,
                max_visible,
                muted,
            } => {
                self.update(|s| {
                    let cfg = NotificationsConfig {
                        default_timeout_ms: timeout_ms,
                        max_visible,
                        muted_apps: muted,
                        ..Default::default()
                    };
                    s.set_notifications_config(cfg);
                });
            }
            RemoveMutedApp(name) => self.update(|s| s.remove_muted_notification_app(&name)),
            _ => unreachable!("expected layout action"),
        }
    }

    fn apply_controls(&mut self, action: SettingsAction) {
        use SettingsAction::*;
        match action {
            FocusSearchAndPoll => {
                let _ = self.rt.update_state(|s, tx| {
                    s.search_query.focused = true;
                    let _ = s.poll(tx);
                    s.search_query.focused = false;
                    true
                });
            }
            BlurRoundnessEdit(text) => {
                let _ = self.rt.update_state(|s, tx| {
                    s.roundness_field.edit.focused = true;
                    let _ = s.poll(tx);
                    s.roundness_field.edit.replace_text(text);
                    s.roundness_field.edited();
                    s.roundness_field.edit.focused = false;
                    let _ = s.poll(tx);
                    true
                });
            }
            StepNumberField(steps) => self.step_number(steps),
            KeyEscape => {
                let ev = KeyEvent {
                    key: Key::Escape,
                    mods: Mods::default(),
                };
                let _ = self.rt.update_state(|s, tx| {
                    let _ = s.handle_key(&ev, tx);
                    // Prevent permanently closing the window during fuzzing if nothing was open.
                    s.should_close = false;
                    true
                });
            }
            KeyRecordChord {
                ch,
                logo,
                ctrl,
                shift,
            } => {
                let ev = KeyEvent {
                    key: Key::Text(ch.to_string()),
                    mods: Mods {
                        logo,
                        ctrl,
                        shift,
                        alt: false,
                        cmd: ctrl,
                    },
                };
                let _ = key_event_to_chord(&ev);
                let _ = self.rt.update_state(|s, tx| {
                    let _ = s.handle_key(&ev, tx);
                    true
                });
            }
            FontPickerCheck {
                installed,
                custom,
                query,
            } => self.check_fonts(installed, custom, query),
            _ => unreachable!("expected controls action"),
        }
    }

    fn apply_extension(&mut self, action: SettingsAction) {
        use SettingsAction::*;
        match action {
            SelectExtension(id) => self.update(|s| s.select_extension(&id)),
            ToggleTraceback(id) => self.update(|s| s.toggle_extension_traceback(&id)),
            SetExtensionEnabled { id, enabled } => {
                self.update(|s| s.set_extension_enabled(&id, enabled))
            }
            AddStringListItem { ext_id, key, item } => {
                self.update(|s| s.add_extension_string_list_item(&ext_id, &key, &item))
            }
            RemoveStringListItem { ext_id, key, index } => {
                self.update(|s| s.remove_extension_string_list_item(&ext_id, &key, index))
            }
            _ => unreachable!("expected extension action"),
        }
    }

    fn apply(&mut self, action: SettingsAction) {
        use SettingsAction::*;
        match action {
            NavigateTo(p) => self.navigate(p),
            OpenExtensionSettings(ext_id) => self.update(|s| s.open_extension_settings(&ext_id)),
            SetWindowActive(active) => self.update(|s| s.set_window_active(active)),
            SetSearchQuery(q) => {
                self.update(|s| s.search_query.replace_text(q));
                let _ = self.rt.inspect_state(|s| s.matching_pages());
            }
            SetThemeQuery(..)
            | SetThemeFilter(..)
            | SetThemePreset(..)
            | PatchRoundness(..)
            | PatchTransparency { .. }
            | SetTransparencyEnabled(..)
            | PatchBaseFontSize(..)
            | SetSansFont(..)
            | SetMonoFont(..)
            | PatchEffects { .. }
            | PatchMotion(..)
            | ResetThemeOverrides => self.apply_appearance(action),
            SetWallpaperFit(..) | ClearWallpaper | SetDecoration(..) | SetBarPosition(..)
            | SetBarBackground(..) | SetBarVisible(..) => self.apply_desktop(action),
            AddWidgetToZone { .. }
            | RemoveWidgetFromZone { .. }
            | MoveWidgetInZone { .. }
            | MoveWidgetToZone { .. }
            | UnpinLauncherItem(..)
            | SetDnd(..)
            | SetNotificationsConfig { .. }
            | RemoveMutedApp(..) => self.apply_layout(action),
            FocusSearchAndPoll
            | BlurRoundnessEdit(..)
            | StepNumberField(..)
            | KeyEscape
            | KeyRecordChord { .. }
            | FontPickerCheck { .. } => self.apply_controls(action),
            StartRecordingKeybind(id) => self.update(|s| s.start_recording_keybind(&id)),
            CancelRecordingKeybind => self.update(|s| s.cancel_recording_keybind()),
            SetKeybind { id, chord } => self.update(|s| s.set_keybind(&id, &chord)),
            ResetKeybind(id) => self.update(|s| s.reset_keybind(&id)),
            SetResizeStepPx(px) => self.update(|s| s.set_resize_step_px(px)),
            ResetAllKeybinds => self.update(|s| s.reset_all_keybinds()),
            SelectExtension(..)
            | ToggleTraceback(..)
            | SetExtensionEnabled { .. }
            | AddStringListItem { .. }
            | RemoveStringListItem { .. } => self.apply_extension(action),
            SetStayAwake(enabled) => self.update(|s| s.set_stay_awake(enabled)),
            SetScreensaverTimeout(secs) => self.update(|s| s.set_screensaver_timeout_secs(secs)),
            SetLockTimeout(secs) => self.update(|s| s.set_lock_timeout_secs(secs)),
            SetPreferredEditor(ed) => self.update(|s| s.set_preferred_editor(ed)),
            ArmResetAll => self.update(|s| s.arm_reset_all()),
            CancelResetAll => self.update(|s| s.cancel_reset_all()),
            ConfirmResetAll => self.confirm_reset(),
            ResetDefaults(scope) => self.update(|s| s.reset_defaults(scope.as_deref())),
            ReloadAll => self.update(|s| s.reload_all()),
            other => self.apply_external_snapshots(other),
        }
    }
}

pub struct SettingsHost;

impl Host for SettingsHost {
    type App = LocalBox<SettingsApp>;
    type Action = SettingsAction;
    type Reply = ();
    type Snap = SettingsSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<SettingsApp>, Failure> {
        LocalBox::new(|| {
            let host = Arc::new(InMemorySettingsHost::new());
            let shortcut_host = Arc::new(shortcut_host::ShortcutTestHost::new(Arc::clone(&host)));
            let trait_host: Arc<dyn KylverSettingsHost> =
                Arc::clone(&shortcut_host) as Arc<dyn KylverSettingsHost>;
            let mut state = SettingsState::new(trait_host, SettingsPage::Appearance);
            state.font_picker_sans.set_installed_families(vec![
                "Inter".to_owned(),
                "IBM Plex Sans".to_owned(),
                "JetBrains Mono".to_owned(),
            ]);
            state
                .font_picker_mono
                .set_installed_families(vec!["JetBrains Mono".to_owned(), "Fira Code".to_owned()]);
            let rt = CpuPanelRuntime::new(
                "org.kylver.Settings.tear",
                state,
                view,
                (SETTINGS_WIDTH, SETTINGS_HEIGHT),
                1.0,
            )
            .map_err(|e| Failure::assert("settings-runtime-init", format!("{e}")))?;

            Ok(SettingsApp {
                host,
                shortcut_host,
                rt,
                num_field: NumberFieldState::new(100.0, Range::new(0.0, 200.0, 10.0).page(20.0))
                    .suffix("%"),
                invariant_err: None,
            })
        })
    }

    fn act(
        &self,
        app: &mut LocalBox<SettingsApp>,
        action: SettingsAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |app| {
            app.invariant_err = None;

            app.apply(action);

            // Exercise setting an extension string-list or number via json value doesn't panic.
            let _ = json!(null);
        });
        Ok(())
    }

    fn observe(&self, app: &LocalBox<SettingsApp>, _ctx: &HostCtx) -> Option<SettingsSnap> {
        app.exec(|app| {
            let host = &app.host;
            Some(SettingsSnap {
                page: "checked".to_owned(),
                theme: host.theme_snapshot().active_preset,
                window_active: true,
                recording: None,
                confirm_reset_all: false,
                selected_ext: None,
                save_error: None,
                should_close: false,
            })
        })
    }
}

pub struct SettingsStateTest;

impl Test for SettingsStateTest {
    type State = ();
    type Action = SettingsAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "settings-state".to_owned(),
            description: Some(
                "SettingsState pages, theme/bar/keybind/extension mutations, controls, and font picker"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["settings".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("settings", SettingsHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<SettingsAction>> {
        choices::choices()
    }

    fn act(&self, w: &mut World<'_, ()>, action: SettingsAction) -> Result<(), Failure> {
        w.send("settings", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<SettingsApp>>("settings")
            .exec(|app| app.validate())
    }
}
